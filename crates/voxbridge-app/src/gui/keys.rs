//! Clés API de la fenêtre : lues par un fil à part (un trousseau verrouillé
//! attend un mot de passe), gardées en mémoire. Un trousseau illisible n'est
//! relu qu'à la demande : chaque essai peut rouvrir la demande de mot de passe.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::Ui;

use super::VoxApp;
use voxbridge_core::config::ServiceConfig;

use crate::guarded::guarded;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::secrets::{KeyId, KeyRead, KeySource, Lookup, Unreadable, key_tail};

/// Attente d'une lecture demandée (un trousseau ouvert répond en quelques
/// millisecondes) : au-delà, la fenêtre continue sans la clé.
pub(super) const PATIENCE: Duration = Duration::from_millis(200);

/// Ce que la fenêtre sait d'une clé.
enum Slot {
    /// Demandée, pas encore lue.
    Reading,
    Read(Lookup),
}

/// Pourquoi une clé n'est pas là, sans qu'on puisse la dire absente.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Trouble {
    Reading,
    Unreadable(String),
}

impl Trouble {
    /// En quelques mots, à la place de « Pas de clé ».
    pub fn short(&self) -> &'static str {
        match self {
            Self::Reading => tr!("keys.waiting_short"),
            Self::Unreadable(_) => tr!("keys.unreadable_short"),
        }
    }

    /// Avec la cause, ou ce qui est peut-être attendu.
    pub fn text(&self) -> String {
        match self {
            Self::Reading => tr!("keys.waiting").to_owned(),
            Self::Unreadable(e) => tr!("keys.unreadable"),
        }
    }
}

/// Ce qui est su d'une clé, sans elle : à comparer d'une image à l'autre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Seen {
    /// Pas encore lue.
    Unread,
    Unreadable,
    Absent,
    /// Sa fin ([`key_tail`]).
    Tail(String),
}

pub(super) struct KeyStore {
    ask: mpsc::Sender<(KeyId, u64)>,
    answers: mpsc::Receiver<(KeyId, u64, Lookup)>,
    /// Avec le numéro de la demande : la réponse à une demande d'avant un
    /// changement est ignorée.
    slots: HashMap<KeyId, (u64, Slot)>,
    serial: u64,
    /// Une réponse est arrivée depuis le dernier [`Self::collect`].
    arrived: bool,
}

impl KeyStore {
    /// `read` tourne dans un seul fil : une demande de mot de passe à la fois.
    /// Ce fil n'est jamais attendu, même à la fermeture. Son second argument :
    /// le refus qui vient d'être essuyé ([`crate::secrets::lookup_unless`]).
    pub fn new(
        read: impl Fn(&KeyId, Option<Unreadable>) -> Lookup + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let (ask, asked) = mpsc::channel::<(KeyId, u64)>();
        let (answer, answers) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((id, serial)) = asked.recv() {
                let found = guarded(|| read(&id, None));
                let refused = match &found {
                    Err(e) if e.locked => Some(e.clone()),
                    _ => None,
                };
                if answer.send((id, serial, found)).is_err() {
                    break;
                }
                // Refusé une fois : les demandes déjà en attente le disent
                // sans rouvrir la fenêtre du mot de passe.
                if let Some(refusal) = refused {
                    for (id, serial) in asked.try_iter() {
                        let found = guarded(|| read(&id, Some(refusal.clone())));
                        let _ = answer.send((id, serial, found));
                    }
                }
                wake();
            }
        });
        Self {
            ask,
            answers,
            slots: HashMap::new(),
            serial: 0,
            arrived: false,
        }
    }

    fn reading(&self) -> bool {
        self.slots.values().any(|(_, s)| matches!(s, Slot::Reading))
    }

    fn request(&mut self, id: &KeyId) {
        if self.slots.contains_key(id) {
            return;
        }
        self.serial += 1;
        self.slots.insert(id.clone(), (self.serial, Slot::Reading));
        let _ = self.ask.send((id.clone(), self.serial));
    }

    fn put(&mut self, id: KeyId, serial: u64, found: Lookup) {
        if let Some(slot) = self.slots.get_mut(&id)
            && slot.0 == serial
        {
            slot.1 = Slot::Read(found);
            self.arrived = true;
        }
    }

    fn drain(&mut self) {
        let answers: Vec<_> = self.answers.try_iter().collect();
        for (id, serial, found) in answers {
            self.put(id, serial, found);
        }
    }

    /// Range les réponses arrivées ; `true` s'il y en a eu depuis la dernière
    /// fois (même rangées pendant une demande).
    pub fn collect(&mut self) -> bool {
        self.drain();
        std::mem::take(&mut self.arrived)
    }

    /// Demande ces clés et les attend au plus [`PATIENCE`] : sans attente si
    /// le fil est déjà retenu par une autre (mot de passe demandé).
    pub fn ensure(&mut self, ids: &[KeyId]) {
        self.drain();
        let busy = self.reading();
        for id in ids {
            self.request(id);
        }
        if busy {
            return;
        }
        let until = Instant::now() + PATIENCE;
        while self.reading() {
            let left = until.saturating_duration_since(Instant::now());
            match self.answers.recv_timeout(left) {
                Ok((id, serial, found)) => self.put(id, serial, found),
                Err(_) => break,
            }
        }
    }

    /// La clé et son origine, si elle est lue et existe (demandée sinon).
    pub fn get(&mut self, id: &KeyId) -> Option<&(String, KeySource)> {
        self.ensure(std::slice::from_ref(id));
        self.known(id)
    }

    /// La clé qu'il faut à ce service est là ; s'il n'en faut pas, rien n'est
    /// demandé au trousseau.
    pub fn has_needed(&mut self, service: &ServiceConfig) -> bool {
        service.needs_key() && self.get(&KeyId::Service(service.id.clone())).is_some()
    }

    /// La clé déjà lue (rien n'est demandé).
    pub fn known(&self, id: &KeyId) -> Option<&(String, KeySource)> {
        match self.slots.get(id) {
            Some((_, Slot::Read(Ok(found)))) => found.as_ref(),
            _ => None,
        }
    }

    /// Pourquoi la clé n'est pas connue (lecture en cours, trousseau
    /// illisible) ; `None` : lue, ou jamais demandée.
    pub fn trouble(&self, id: &KeyId) -> Option<Trouble> {
        match self.slots.get(id) {
            Some((_, Slot::Reading)) => Some(Trouble::Reading),
            Some((_, Slot::Read(Err(e)))) => Some(Trouble::Unreadable(e.why.clone())),
            _ => None,
        }
    }

    pub fn seen(&self, id: &KeyId) -> Seen {
        match self.slots.get(id) {
            None | Some((_, Slot::Reading)) => Seen::Unread,
            Some((_, Slot::Read(Err(_)))) => Seen::Unreadable,
            Some((_, Slot::Read(Ok(None)))) => Seen::Absent,
            Some((_, Slot::Read(Ok(Some((key, _)))))) => Seen::Tail(key_tail(key)),
        }
    }

    /// Ce qui cache des clés : un trousseau illisible, sinon pas encore lu.
    pub fn any_trouble(&self) -> Option<Trouble> {
        let mut waiting = None;
        for id in self.slots.keys() {
            match self.trouble(id) {
                Some(t @ Trouble::Unreadable(_)) => return Some(t),
                other => waiting = waiting.or(other),
            }
        }
        waiting
    }

    /// La clé ne manque pas à coup sûr : présente, ou pas encore sue (ce qui
    /// part en ligne ne doit pas être oublié).
    pub fn may_exist(&self, id: &KeyId) -> bool {
        !matches!(self.slots.get(id), Some((_, Slot::Read(Ok(None)))))
    }

    /// La clé, telle qu'on la sait : pas encore lue ou illisible, c'est dit.
    pub fn read(&self, id: &KeyId) -> KeyRead {
        match self.trouble(id) {
            Some(trouble) => Err(trouble.short().to_owned()),
            None => Ok(self.known(id).map(|(key, _)| key.clone())),
        }
    }

    /// Toutes les clés demandées, pour un fil qui ne doit pas lire le
    /// trousseau.
    pub fn snapshot(&self) -> HashMap<KeyId, KeyRead> {
        self.slots
            .keys()
            .map(|id| (id.clone(), self.read(id)))
            .collect()
    }

    /// La clé vient d'être enregistrée ici : connue sans relire.
    pub fn saved(&mut self, id: KeyId, key: &str) {
        self.serial += 1;
        let found = Ok(Some((key.trim().to_owned(), KeySource::Keyring)));
        self.slots.insert(id, (self.serial, Slot::Read(found)));
    }

    /// La clé a pu changer : relue à la prochaine demande.
    pub fn forget(&mut self, id: &KeyId) {
        self.slots.remove(id);
    }

    /// « Réessayer » : redemande les clés illisibles.
    pub fn retry(&mut self) {
        let failed: Vec<KeyId> = self
            .slots
            .iter()
            .filter(|(_, (_, s))| matches!(s, Slot::Read(Err(_))))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &failed {
            self.slots.remove(id);
        }
        self.ensure(&failed);
    }
}

impl VoxApp {
    /// « Réessayer » un trousseau illisible : la demande de mot de passe peut
    /// se rouvrir.
    pub(super) fn retry_keys_button(&mut self, ui: &mut Ui) {
        if kit::button(ui, icons::KEY, tr!("common.try_again"), Button::Quiet, true).clicked() {
            self.keys.retry();
            self.note_gemini_key();
        }
    }

    /// Dit, s'il y a lieu, que le trousseau cache des clés.
    pub(super) fn keyring_notice(&mut self, ui: &mut Ui) -> bool {
        let Some(trouble) = self.keys.any_trouble() else {
            return false;
        };
        let warn = crate::theme::pal().warn;
        kit::callout_with(ui, warn, &trouble.text(), |ui| {
            if matches!(trouble, Trouble::Unreadable(_)) {
                self.retry_keys_button(ui);
            }
        });
        ui.add_space(12.0);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use voxbridge_core::config::TriageProtocol;

    use super::*;
    use crate::i18n::stopped_unexpectedly;

    fn unreadable(why: &str, locked: bool) -> Lookup {
        let why = why.to_owned();
        Err(Unreadable { why, locked })
    }

    fn found(key: &str) -> Lookup {
        Ok(Some((key.to_owned(), KeySource::Keyring)))
    }

    /// Réserve dont chaque lecture répond `answer(clé, rang de la lecture)` ;
    /// après un refus, il est répété sans compter de lecture.
    fn store(
        answer: impl Fn(&KeyId, usize) -> Lookup + Send + 'static,
    ) -> (KeyStore, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        let read = move |id: &KeyId, refused: Option<Unreadable>| match refused {
            Some(refusal) => Err(refusal),
            None => answer(id, count.fetch_add(1, Ordering::SeqCst)),
        };
        (KeyStore::new(read, || {}), reads)
    }

    /// Un trousseau fermé ne se montre pas pour un serveur sans clé.
    #[test]
    fn a_service_without_a_key_asks_for_nothing() {
        let (mut keys, reads) = store(|_, _| unreadable("verrouillé", true));
        let mut service = ServiceConfig {
            id: "ici".into(),
            protocol: TriageProtocol::Chat,
            keyless: true,
            ..ServiceConfig::default()
        };
        assert!(!keys.has_needed(&service));
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(keys.any_trouble(), None);
        service.keyless = false;
        assert!(!keys.has_needed(&service));
        assert!(keys.any_trouble().is_some());
    }

    #[test]
    fn a_key_is_read_once() {
        let (mut keys, reads) = store(|_, _| found("abc"));
        assert_eq!(keys.get(&KeyId::Gemini).unwrap().0, "abc");
        assert_eq!(keys.get(&KeyId::Gemini).unwrap().0, "abc");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        // Rangée pendant la demande, encore signalée.
        assert!(keys.collect());
        assert!(!keys.collect());
        assert!(keys.may_exist(&KeyId::Gemini));
        assert_eq!(keys.snapshot()[&KeyId::Gemini], Ok(Some("abc".to_owned())));
    }

    /// « Réessayer » se voit de qui compare ce qui est su, la clé jamais
    /// montrée.
    #[test]
    fn a_retry_changes_what_is_seen() {
        let (mut keys, _) = store(|_, n| match n {
            0 => unreadable("verrouillé", false),
            _ => found("sk-secrete-1234"),
        });
        let id = KeyId::Service("groq".into());
        assert_eq!(keys.seen(&id), Seen::Unread);
        keys.ensure(std::slice::from_ref(&id));
        assert_eq!(keys.seen(&id), Seen::Unreadable);
        assert_eq!(keys.seen(&id), keys.seen(&id));
        keys.retry();
        assert_eq!(keys.seen(&id), Seen::Tail("1234".into()));
        assert!(!format!("{:?}", keys.seen(&id)).contains("secrete"));
    }

    #[test]
    fn an_unreadable_keyring_is_not_an_absent_key_and_waits_for_a_retry() {
        let (mut keys, reads) = store(|_, n| match n {
            0 => unreadable("verrouillé", false),
            _ => found("abc"),
        });
        assert!(keys.get(&KeyId::Gemini).is_none());
        assert!(keys.get(&KeyId::Gemini).is_none());
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(
            keys.trouble(&KeyId::Gemini),
            Some(Trouble::Unreadable("verrouillé".into()))
        );
        assert!(keys.may_exist(&KeyId::Gemini));
        assert_eq!(keys.any_trouble(), keys.trouble(&KeyId::Gemini));
        keys.retry();
        assert_eq!(keys.known(&KeyId::Gemini).unwrap().0, "abc");
        assert_eq!(keys.trouble(&KeyId::Gemini), None);
    }

    #[test]
    fn a_blocked_keyring_holds_the_window_only_once() {
        let (release, held) = mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let (mut keys, _) = store(move |_, _| {
            let _ = held.lock().map(|h| h.recv());
            Ok(None)
        });
        let start = Instant::now();
        assert!(keys.get(&KeyId::Gemini).is_none());
        assert!(start.elapsed() >= PATIENCE);
        let start = Instant::now();
        assert!(keys.get(&KeyId::Service("a".into())).is_none());
        assert!(start.elapsed() < PATIENCE);
        assert_eq!(keys.trouble(&KeyId::Gemini), Some(Trouble::Reading));
        assert!(keys.may_exist(&KeyId::Gemini));
        drop(release);
    }

    /// Une lecture qui plante est une clé illisible, et la suivante est lue.
    #[test]
    fn a_reading_that_crashes_is_said() {
        let (mut keys, _) = store(|_, n| {
            assert!(n > 0, "essai");
            found("abc")
        });
        assert!(keys.get(&KeyId::Gemini).is_none());
        assert_eq!(
            keys.trouble(&KeyId::Gemini),
            Some(Trouble::Unreadable(stopped_unexpectedly().to_owned()))
        );
        keys.retry();
        assert_eq!(keys.known(&KeyId::Gemini).unwrap().0, "abc");
    }

    #[test]
    fn an_answer_older_than_a_change_is_ignored() {
        let (release, held) = mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let (mut keys, _) = store(move |_, _| {
            let _ = held.lock().map(|h| h.recv());
            found("ancienne")
        });
        assert!(keys.get(&KeyId::Gemini).is_none());
        keys.saved(KeyId::Gemini, " nouvelle ");
        drop(release);
        std::thread::sleep(PATIENCE);
        keys.collect();
        assert_eq!(keys.known(&KeyId::Gemini).unwrap().0, "nouvelle");
    }

    /// Mot de passe refusé : les clés déjà en attente ne le redemandent pas ;
    /// un autre échec de lecture n'arrête rien.
    #[test]
    fn a_refused_keyring_is_asked_once_for_the_keys_already_queued() {
        for (locked, expected) in [(true, 1), (false, 3)] {
            let (release, held) = mpsc::channel::<()>();
            let held = std::sync::Mutex::new(held);
            let (mut keys, reads) = store(move |_, n| {
                if n == 0 {
                    let _ = held.lock().map(|h| h.recv());
                }
                unreadable("refusé", locked)
            });
            let ids = ["a", "b", "c"].map(|id| KeyId::Service(id.to_owned()));
            keys.ensure(&ids);
            drop(release);
            std::thread::sleep(PATIENCE);
            keys.collect();
            let trouble = Some(Trouble::Unreadable("refusé".into()));
            assert_eq!(keys.trouble(&ids[2]), trouble);
            assert_eq!(reads.load(Ordering::SeqCst), expected);
        }
    }
}
