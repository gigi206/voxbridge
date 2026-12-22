//! Assistant d'une session, hors de la fenêtre de voxbridge : un fil reçoit
//! les appuis (bouton de l'onglet, raccourci, commande), tient la réponse à
//! l'écran ([`AnswerScreen`]) dans la superposition de la session et publie
//! un état pour l'onglet. Rien ne dépend du redessin de la fenêtre (cachée
//! dans la barre du haut, elle n'est plus redessinée).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use voxbridge_core::assistant::Card;
use voxbridge_core::config::TriageProtocol;
use voxbridge_core::local_decision;

use super::local_server::{self, Start};
use super::screen::{AnswerScreen, Given, MAX_GIVEN};
use super::{Assistant, AssistantEvent, AssistantSettings, TextAccess, TriageAccess};
use crate::i18n::tr;
use crate::overlay::{Answer, Order, OverlayError};
use crate::seance::Access;
use crate::secrets;

/// Attente d'un appui entre deux passages : une réponse prête est à l'écran
/// au plus tant après l'appui (plus le passage du fil de l'assistant).
const TICK: Duration = Duration::from_millis(50);
/// Fiches gardées pour l'onglet.
const MAX_CARDS: usize = 100;

/// État de l'assistant pour l'onglet.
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
    /// Heure locale de l'instant 0 de la session (heure des réponses).
    pub clock: Option<chrono::DateTime<chrono::Local>>,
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
    /// Verdicts donnés par le secours.
    pub relayed: u32,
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
    view.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct RunnerOptions {
    /// Clé Gemini ; `None` : lue dans le fil (le trousseau peut faire
    /// attendre).
    pub key: Option<String>,
    /// Réponse dans la superposition de la session.
    pub screen: bool,
    /// Copie de chaque événement (commande : affichage et journal).
    pub forward: Option<mpsc::Sender<AssistantEvent>>,
    /// Appelé à chaque changement de l'état.
    pub notify: Arc<dyn Fn() + Send + Sync>,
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

/// Événement de l'assistant reporté dans l'état de l'onglet (hors réponse).
fn note(view: &mut AssistantView, event: &AssistantEvent) {
    match event {
        AssistantEvent::Card { card, .. } => {
            view.cards.push(card.clone());
            let extra = view.cards.len().saturating_sub(MAX_CARDS);
            view.cards.drain(..extra);
            view.cards_error = None;
        }
        AssistantEvent::CardsFailed { message, .. } => view.cards_error = Some(message.clone()),
        AssistantEvent::Calls { model, today } => view.calls = Some((model.clone(), *today)),
        AssistantEvent::Triaged { keep, relayed, .. } => {
            let t = view.triage.get_or_insert_default();
            if *keep {
                t.kept += 1;
            } else {
                t.skipped += 1;
            }
            t.relayed += u32::from(*relayed);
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
            view.triage.get_or_insert_default().error = Some(tr!(
                format!("{model} sauté 1 min après 3 échecs de suite"),
                format!("{model} skipped for 1 min after 3 failures in a row"),
                format!("{model} 连续失败 3 次，暂停 1 分钟"),
            ));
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
    let gemini_key = options.key.clone().or_else(|| {
        wants_gemini
            .then(secrets::gemini_api_key)
            .flatten()
            .map(|(key, _)| key)
    });
    let (text, text_notes) =
        match TextAccess::resolve(&settings, gemini_key.as_deref(), secrets::service_key) {
            Ok(found) => found,
            Err(e) => {
                fail(e);
                return;
            }
        };
    // Clé de chaque serveur du tri : celle de son service ; une passerelle
    // donnée à la main (commande) prend celle du trousseau, sinon de la
    // variable. Une passerelle sans clé est écartée : elle refuserait, et le
    // texte des répliques ne lui est pas envoyé pour rien.
    let mut settings = settings;
    let (chain, triage_keys): (Vec<_>, Vec<_>) = std::mem::take(&mut settings.triage)
        .into_iter()
        .map(|t| {
            let key = match &t.service {
                Some(id) => secrets::service_credential(id, t.keyless),
                None if t.protocol != TriageProtocol::SystemOne => {
                    secrets::triage_api_key().map(|(key, _)| key)
                }
                None => None,
            };
            (t, key)
        })
        .filter(|(t, key)| t.protocol == TriageProtocol::SystemOne || key.is_some())
        .unzip();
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
                    server_notes.push(
                        tr!(
                            "d3-mini : chargement sur la carte graphique…",
                            "d3-mini: loading onto the graphics card…",
                            "d3-mini：正在加载到显卡…",
                        )
                        .to_owned(),
                    );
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
    if let Some((at, why)) = failed {
        let then = without_d3_mini(at, settings.triage.len());
        server_notes.push(tr!(
            format!("d3-mini ne peut pas être lancé : {why}. {then}"),
            format!("d3-mini can't be started: {why}. {then}"),
            format!("无法启动 d3-mini：{why}。{then}"),
        ));
    }
    let (tx, events) = mpsc::channel();
    let cards_on_screen = settings.cards_on_screen;
    let assistant = match Assistant::start(&seance, settings, text, triage, tx) {
        Ok(a) => a,
        Err(e) => {
            fail(tr!(
                format!("démarrage impossible : {e}"),
                format!("can't start: {e}"),
                format!("无法启动：{e}"),
            ));
            return;
        }
    };
    {
        let mut v = lock_view(view);
        v.running = true;
        v.triage = triage_on.then(TriageView::default);
        v.clock = chrono::TimeDelta::from_std(seance.t0().elapsed())
            .ok()
            .map(|since| chrono::Local::now() - since);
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
                let order = answer.clone().map_or(Order::NoAnswer, Order::Answer);
                match overlay.send(&order) {
                    Ok(()) => {}
                    // voxbridge se ferme.
                    Err(OverlayError::Closed) => on_screen = false,
                    Err(OverlayError::Failed(e)) => {
                        lock_view(view).error = Some(tr!(
                            format!("réponse à l'écran : {e}"),
                            format!("on-screen answer: {e}"),
                            format!("屏幕上的回答：{e}"),
                        ));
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
        (_, 0) => tr!(
            "Chaque réplique part, sans tri.",
            "Every line is sent, without triage.",
            "每句话都会发送，不做筛选。",
        ),
        (0, _) => tr!(
            "Le tri passe par son secours.",
            "Triage goes through its backup.",
            "筛选改由备用模型进行。",
        ),
        _ => tr!(
            "Le tri continue sans son secours.",
            "Triage carries on without its backup.",
            "筛选继续，但不使用备用模型。",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(without_d3_mini(0, 1), "Le tri passe par son secours.");
        let mut endpoints = vec!["service", "d3-mini"];
        let mut list = vec![access(true), access(false)];
        assert_eq!(prune(&mut endpoints, &mut list).len(), 1);
        assert_eq!(endpoints, ["service"]);
        assert_eq!(without_d3_mini(1, 1), "Le tri continue sans son secours.");
        let mut endpoints = vec!["d3-mini"];
        let mut list = vec![access(false)];
        assert!(prune(&mut endpoints, &mut list).is_empty());
        assert!(endpoints.is_empty());
        assert_eq!(without_d3_mini(0, 0), "Chaque réplique part, sans tri.");
    }
}
