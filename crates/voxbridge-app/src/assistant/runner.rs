//! Assistant d'une session, hors de la fenêtre de voxbridge : un fil reçoit
//! les appuis (bouton de la page, raccourci, commande), tient la réponse à
//! l'écran ([`AnswerScreen`]) dans la superposition de la session et publie
//! un état pour la page. Rien ne dépend du redessin de la fenêtre (cachée
//! dans la barre du haut, elle n'est plus redessinée).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use voxbridge_core::assistant::Card;
use voxbridge_core::config::{self, DecisionEndpoint, TriageProtocol};
use voxbridge_core::local_decision;
use voxbridge_core::sync::LockExt as _;

use super::local_server::{self, Start};
use super::screen::{AnswerScreen, Given, MAX_GIVEN, named};
use super::{Assistant, AssistantEvent, AssistantSettings, TextAccess, TriageAccess};
use crate::i18n::tr;
use crate::overlay::{Answer, Order, OverlayError};
use crate::seance::{Access, lock_transcript};
use crate::secrets::KeyId;

/// Attente d'un appui entre deux passages : une réponse prête est à l'écran
/// au plus tant après l'appui (plus le passage du fil de l'assistant).
const TICK: Duration = Duration::from_millis(50);
/// Fiches gardées pour la page.
const MAX_CARDS: usize = 100;

/// État de l'assistant pour la page.
#[derive(Debug, Clone, Default)]
pub struct AssistantView {
    /// Démarré : clé trouvée, fil de l'assistant lancé.
    pub running: bool,
    /// Ce qui est à l'écran (réponse, attente, fiche).
    pub answer: Option<Answer>,
    /// Réponses montrées pendant la session, la plus récente en dernier ;
    /// gardées après l'arrêt.
    pub given: Vec<Given>,
    /// Celle de `given` à l'écran.
    pub given_on_screen: Option<usize>,
    /// Fiches du mode auto, la plus récente en dernier.
    pub cards: Vec<Card>,
    /// Appels du jour au modèle principal.
    pub calls: Option<(String, u32)>,
    /// Échec du démarrage, ou de la réponse à l'écran.
    pub error: Option<String>,
    /// Dernière demande de fiches en échec (ses répliques sont redemandées).
    pub cards_error: Option<String>,
    /// Tri du mode auto, s'il est actif.
    pub triage: Option<TriageView>,
    /// Modèles de texte écartés au démarrage (un autre sert).
    pub notices: Vec<String>,
}

/// Tri du mode auto pendant la session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TriageView {
    pub kept: u32,
    pub skipped: u32,
    /// Dernier échec (réplique gardée), effacé au verdict suivant.
    pub error: Option<String>,
    /// d3-mini sur cette machine : dernier état (lancé, prêt, arrêté…).
    pub server: Option<String>,
}

impl AssistantView {
    /// Nouvel assistant sur la même séance : réponses, fiches et appels du
    /// jour restent, le reste repart de zéro.
    fn resume(&mut self) {
        *self = Self {
            given: std::mem::take(&mut self.given),
            cards: std::mem::take(&mut self.cards),
            calls: self.calls.take(),
            ..Self::default()
        };
    }
}

pub type SharedView = Arc<Mutex<AssistantView>>;

pub fn lock_view(view: &SharedView) -> MutexGuard<'_, AssistantView> {
    view.locked()
}

/// Où le fil de l'assistant trouve les clés.
pub type KeyReader = Box<dyn Fn(&KeyId) -> Option<String> + Send>;

pub struct RunnerOptions {
    /// [`crate::secrets::value`] pour une commande ; la fenêtre donne celles
    /// qu'elle a lues.
    pub keys: KeyReader,
    /// Réponse dans la superposition de la session.
    pub screen: bool,
    /// Copie de chaque événement (commande : affichage et journal).
    pub forward: Option<mpsc::Sender<AssistantEvent>>,
    /// Appelé à chaque changement de l'état.
    pub notify: Arc<dyn Fn() + Send + Sync>,
    /// L'arrêt de l'assistant d'avant, s'il finit encore : attendu avant tout,
    /// sinon son d3-mini répond encore et aucun autre n'est lancé.
    pub after: Option<JoinHandle<()>>,
}

/// Assistant en cours et son fil ; arrêtés quand il est lâché (demandes en
/// cours annulées, réponse retirée de l'écran).
pub struct AssistantRunner {
    presses: mpsc::Sender<()>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    view: SharedView,
}

impl AssistantRunner {
    /// `view` : celle de la séance (ses réponses d'avant restent en tête).
    pub fn start(
        seance: Access,
        settings: AssistantSettings,
        options: RunnerOptions,
        view: SharedView,
    ) -> Result<Self, String> {
        let (presses, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, shared) = (stop.clone(), view.clone());
        let join = std::thread::Builder::new()
            .name("assistant-ecran".into())
            .spawn(move || run(seance, settings, options, &rx, &flag, &shared))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            presses,
            stop,
            join: Some(join),
            view,
        })
    }

    /// Appui (bouton, raccourci).
    pub fn press(&self) {
        let _ = self.presses.send(());
    }

    /// Émetteur d'appuis, pour un autre fil (raccourci global).
    pub fn presses(&self) -> mpsc::Sender<()> {
        self.presses.clone()
    }

    pub fn view(&self) -> SharedView {
        self.view.clone()
    }
}

impl Drop for AssistantRunner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Événement de l'assistant reporté dans l'état de la page (hors réponse).
fn note(view: &mut AssistantView, event: &AssistantEvent) {
    match event {
        AssistantEvent::Card { card, .. } => {
            view.cards.push(card.clone());
            let extra = view.cards.len().saturating_sub(MAX_CARDS);
            view.cards.drain(..extra);
        }
        AssistantEvent::CardsDone { .. } => view.cards_error = None,
        AssistantEvent::CardsFailed { message, .. } => view.cards_error = Some(message.clone()),
        AssistantEvent::Calls { model, today } => view.calls = Some((model.clone(), *today)),
        AssistantEvent::Triaged { keep, relayed, .. } => {
            let t = view.triage.get_or_insert_default();
            if *keep {
                t.kept += 1;
            } else {
                t.skipped += 1;
            }
            if !relayed {
                t.error = None;
            }
        }
        AssistantEvent::TriageFailed { message, .. } => {
            let t = view.triage.get_or_insert_default();
            t.kept += 1;
            t.error = Some(message.clone());
        }
        AssistantEvent::TriagePaused { model, .. } => {
            view.triage.get_or_insert_default().error =
                Some(tr!("assistant_runner.skipped_for_1_min_after_3"));
        }
        AssistantEvent::TriageServer { message, .. } => {
            view.triage.get_or_insert_default().server = Some(message.clone());
        }
        AssistantEvent::Notice { message, .. } => view.notices.push(message.clone()),
        _ => {}
    }
}

fn run(
    seance: Access,
    settings: AssistantSettings,
    options: RunnerOptions,
    presses: &mpsc::Receiver<()>,
    stop: &AtomicBool,
    view: &SharedView,
) {
    if let Some(previous) = options.after {
        let _ = previous.join();
    }
    // Arrêté pendant cette attente : rien n'est lancé.
    if stop.load(Ordering::Relaxed) {
        return;
    }
    let notify = options.notify.clone();
    // Réponses des assistants d'avant dans la séance : gardées en tête.
    let earlier: Vec<Given> = {
        let mut v = lock_view(view);
        v.resume();
        let extra = v.given.len().saturating_sub(MAX_GIVEN);
        v.given.drain(..extra);
        v.given.clone()
    };
    let fail = |message: String| {
        lock_view(view).error = Some(message);
        notify();
    };
    // Clé de chaque modèle de texte : Gemini (lue seulement s'il en sert un),
    // ou celle de son service. Un modèle sans clé est écarté, le suivant sert.
    let wants_gemini = settings
        .cards
        .iter()
        .chain(&settings.ask)
        .any(|r| matches!(r, Ok(ep) if ep.service.is_none()));
    let keys = &options.keys;
    let service_key = |id: &str| keys(&KeyId::Service(id.to_owned()));
    let gemini_key = wants_gemini.then(|| keys(&KeyId::Gemini)).flatten();
    let (text, text_notes) =
        match TextAccess::resolve(&settings, gemini_key.as_deref(), service_key) {
            Ok(found) => found,
            Err(e) => {
                fail(e);
                return;
            }
        };
    let mut settings = settings;
    let (chain, triage_keys, keyless_out) =
        keyed_triage(std::mem::take(&mut settings.triage), keys);
    settings.triage = chain;
    // d3-mini sur cette machine : lancé ici s'il ne répond pas. Ce fil vit
    // autant que l'assistant ; le serveur meurt avec lui.
    let mut servers = Vec::new();
    let mut server_notes = Vec::new();
    // d3-mini qui ne peut pas être lancé est écarté : chaque réplique ne
    // l'attend pas pour rien ; son secours prend le relais, s'il y en a un.
    let mut failed = None;
    let mut triage: Vec<Option<TriageAccess>> = settings
        .triage
        .iter()
        .zip(triage_keys)
        .enumerate()
        .map(|(at, (ep, key))| {
            let ready = match local_decision::managed_port(ep).map(local_server::start) {
                Some(Start::Running(server)) => {
                    server_notes
                        .push(tr!("assistant_runner.d3_mini_loading_onto_the_graphics").to_owned());
                    let ready = server.ready();
                    servers.push(server);
                    Some(ready)
                }
                Some(Start::Failed(why)) => {
                    failed = Some((at, why));
                    return None;
                }
                Some(Start::Answering) | None => None,
            };
            Some(TriageAccess { key, ready })
        })
        .collect();
    let triage = prune(&mut settings.triage, &mut triage);
    let triage_on = !settings.triage.is_empty();
    for name in keyless_out {
        server_notes.push(tr!("assistant.set_aside_no_key_for"));
    }
    if let Some((at, why)) = failed {
        let then = without_d3_mini(at, settings.triage.len());
        server_notes.push(tr!("assistant_runner.d3_mini_cant_be_started"));
    }
    let (tx, events) = mpsc::channel();
    let cards_on_screen = settings.cards_on_screen;
    let assistant = match Assistant::start(&seance, settings, text, triage, tx) {
        Ok(a) => a,
        Err(e) => {
            fail(tr!("assistant_runner.cant_start"));
            return;
        }
    };
    {
        let mut v = lock_view(view);
        v.running = true;
        v.triage = triage_on.then(TriageView::default);
    }
    let forward = |event: AssistantEvent| {
        if let Some(f) = &options.forward {
            let _ = f.send(event);
        }
    };
    let server_event = |message: String| {
        let event = AssistantEvent::TriageServer {
            message,
            at: seance.now(),
        };
        note(&mut lock_view(view), &event);
        forward(event);
    };
    for message in server_notes {
        if triage_on {
            server_event(message);
        } else {
            // Plus de tri : une remarque générale, pas des chiffres de tri.
            let event = AssistantEvent::Notice {
                message,
                at: seance.now(),
            };
            note(&mut lock_view(view), &event);
            forward(event);
        }
    }
    for message in text_notes {
        let event = AssistantEvent::Notice {
            message,
            at: seance.now(),
        };
        note(&mut lock_view(view), &event);
        forward(event);
    }
    notify();
    let mut screen = AnswerScreen::new(cards_on_screen);
    let mut on_screen = options.screen;
    let overlay = seance.screen();
    // Tenue tant qu'il tourne : une page qui s'arrête (une traduction
    // relancée, la Conversation) ne lui retire pas l'écran.
    let held = on_screen.then(|| {
        // Superposition arrêtée plus tôt dans la session : relancée.
        overlay.retry();
        overlay.keep()
    });
    // Appuis faits pendant le chargement : un seul, sinon le deuxième
    // cacherait la réponse demandée par le premier.
    if presses.try_iter().count() > 0 {
        assistant.press();
    }
    while !stop.load(Ordering::Relaxed) {
        match presses.recv_timeout(TICK) {
            Ok(()) => assistant.press(),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let mut changed = false;
        let mut screen_changed = false;
        for event in events.try_iter() {
            screen_changed |= screen.on_event(&event);
            note(&mut lock_view(view), &event);
            changed = true;
            forward(event);
        }
        for server in &mut servers {
            if let Some(message) = server.poll() {
                server_event(message);
                changed = true;
            }
        }
        screen_changed |= screen.tick(seance.now());
        if screen_changed {
            let answer = screen.view().cloned();
            if on_screen {
                let order = answer.as_ref().map_or(Order::NoAnswer, |a| {
                    Order::Answer(named(a, &lock_transcript(&seance.transcript())))
                });
                match overlay.send(&order) {
                    Ok(()) => {}
                    // voxbridge se ferme.
                    Err(OverlayError::Closed) => on_screen = false,
                    Err(OverlayError::Failed(e)) => {
                        lock_view(view).error = Some(tr!("assistant_runner.on_screen_answer"));
                        on_screen = false;
                    }
                }
            }
            let mut v = lock_view(view);
            v.answer = answer;
            v.given = earlier.iter().chain(screen.given()).cloned().collect();
            v.given_on_screen = screen
                .given()
                .iter()
                .rposition(|g| screen.on_screen(g))
                .map(|i| earlier.len() + i);
        }
        if changed || screen_changed {
            notify();
        }
    }
    // Demandes en cours annulées, derniers événements transmis ; d3-mini
    // lancé ici arrêté.
    drop(assistant);
    drop(servers);
    for event in events.try_iter() {
        note(&mut lock_view(view), &event);
        forward(event);
    }
    if on_screen && screen.view().is_some() {
        let _ = overlay.send(&Order::NoAnswer);
    }
    drop(held);
    let mut v = lock_view(view);
    v.running = false;
    v.answer = None;
    v.given_on_screen = None;
    drop(v);
    notify();
}

/// Retire du tri les serveurs écartés (`None` dans `access`), en gardant
/// les deux listes alignées.
fn prune<E>(endpoints: &mut Vec<E>, access: &mut Vec<Option<TriageAccess>>) -> Vec<TriageAccess> {
    let mut kept = access.iter().map(Option::is_some);
    endpoints.retain(|_| kept.next().unwrap_or(true));
    access.drain(..).flatten().collect()
}

/// Ce que devient le tri quand d3-mini, `at`-ième serveur (0 : le choix),
/// ne peut pas être lancé et qu'il en reste `left`.
fn without_d3_mini(at: usize, left: usize) -> &'static str {
    match (at, left) {
        (_, 0) => tr!("assistant_runner.every_line_is_sent_without_triage"),
        (0, _) => tr!("assistant_runner.triage_goes_through_its_backup"),
        _ => tr!("assistant_runner.triage_carries_on_without_its_backup"),
    }
}

/// Clé de chaque serveur du tri : celle de son service ; une passerelle donnée
/// à la main (commande) prend celle du trousseau, sinon de la variable. Une
/// passerelle sans clé est écartée : elle refuserait, et le texte des répliques
/// ne lui est pas envoyé pour rien. La clé d'un serveur System One est
/// facultative. Rend les serveurs gardés, leurs clés, et le modèle de chaque
/// serveur écarté, à dire.
fn keyed_triage(
    servers: Vec<DecisionEndpoint>,
    keys: impl Fn(&KeyId) -> Option<String>,
) -> (Vec<DecisionEndpoint>, Vec<Option<String>>, Vec<String>) {
    let (mut kept, mut kept_keys, mut out) = (Vec::new(), Vec::new(), Vec::new());
    for server in servers {
        let system_one = server.protocol == TriageProtocol::SystemOne;
        let key = match &server.service {
            Some(id) => config::service_credential(id, server.keyless, |id| {
                keys(&KeyId::Service(id.to_owned()))
            }),
            None if !system_one => keys(&KeyId::Triage),
            None => None,
        };
        if key.is_none() && !system_one {
            out.push(server.model);
        } else {
            kept.push(server);
            kept_keys.push(key);
        }
    }
    (kept, kept_keys, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sans sa clé, une passerelle ne reçoit rien et c'est dit ; un serveur
    /// System One, dont la clé est facultative, sert quand même.
    #[test]
    fn a_keyless_gateway_is_left_out_and_said() {
        let server = |protocol, model: &str, service: Option<&str>| DecisionEndpoint {
            protocol,
            base_url: "http://127.0.0.1:1".into(),
            model: model.into(),
            threshold: 50,
            service: service.map(str::to_owned),
            keyless: false,
        };
        let servers = vec![
            server(TriageProtocol::Chat, "sans-cle", Some("a")),
            server(TriageProtocol::SystemOne, "facultative", Some("b")),
            server(TriageProtocol::Chat, "passerelle", None),
            server(TriageProtocol::Chat, "avec-cle", Some("c")),
        ];
        let (kept, keys, out) = keyed_triage(servers, |id| {
            (id == &KeyId::Service("c".into())).then(|| "k".to_owned())
        });
        let models: Vec<&str> = kept.iter().map(|s| s.model.as_str()).collect();
        assert_eq!(models, ["facultative", "avec-cle"]);
        assert_eq!(keys, [None, Some("k".to_owned())]);
        assert_eq!(out, ["sans-cle", "passerelle"]);
    }

    /// d3-mini écarté : les serveurs restants gardent leur rang, et le
    /// message dit qui trie encore.
    #[test]
    fn a_d3_mini_that_cannot_start_is_left_out() {
        let access = |ready: bool| {
            ready.then_some(TriageAccess {
                key: None,
                ready: None,
            })
        };
        let mut endpoints = vec!["d3-mini", "service"];
        let mut list = vec![access(false), access(true)];
        assert_eq!(prune(&mut endpoints, &mut list).len(), 1);
        assert_eq!(endpoints, ["service"]);
        assert_eq!(without_d3_mini(0, 1), "Le tri passe par son relais.");
        let mut endpoints = vec!["service", "d3-mini"];
        let mut list = vec![access(true), access(false)];
        assert_eq!(prune(&mut endpoints, &mut list).len(), 1);
        assert_eq!(endpoints, ["service"]);
        assert_eq!(without_d3_mini(1, 1), "Le tri continue sans son relais.");
        let mut endpoints = vec!["d3-mini"];
        let mut list = vec![access(false)];
        assert!(prune(&mut endpoints, &mut list).is_empty());
        assert!(endpoints.is_empty());
        assert_eq!(without_d3_mini(0, 0), "Chaque réplique part, sans tri.");
    }

    /// Une demande de fiches réussie efface l'échec affiché, même sans fiche.
    #[test]
    fn a_successful_request_clears_the_last_failure() {
        let mut view = AssistantView::default();
        let message = "quota".to_owned();
        note(&mut view, &AssistantEvent::CardsFailed { message, at: 1.0 });
        assert!(view.cards_error.is_some());
        note(&mut view, &AssistantEvent::CardsDone { at: 2.0 });
        assert_eq!(view.cards_error, None);
    }
}
