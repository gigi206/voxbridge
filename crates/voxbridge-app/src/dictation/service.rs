//! Service de dictée : reconnaissance, frappe et bulle reliées dans un thread
//! à part ; les appuis du raccourci lui arrivent de la session des raccourcis
//! de l'appli ([`ShortcutSink`], `crate::shortcuts`). La fenêtre n'est plus
//! redessinée quand elle est réduite ou cachée sous Wayland : la dictée ne
//! doit pas dépendre d'elle, qui ne fait qu'afficher les événements.

use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::bubble::{BubbleProcess, Order};
use crate::flows::SharedPw;
use crate::i18n::tr;

use super::portal::{Portal, PortalEvent};
use super::{Dictation, DictationEvent, DictationSettings, TranslationResult, join_within};

/// Événement montré par la fenêtre.
#[derive(Debug, Clone, PartialEq)]
pub enum ServiceEvent {
    Dictation(DictationEvent),
    Portal(PortalEvent),
    /// Bulle indisponible (pas de XWayland…).
    NoBubble(String),
}

enum Msg {
    /// Essai depuis la fenêtre : texte affiché, jamais tapé.
    TrialPress,
    TrialRelease,
    Authorize,
    Reconfigure(Box<DictationSettings>, Option<String>),
    ModelsChanged,
    Quit,
    Dictation(DictationEvent),
    Portal(PortalEvent),
}

pub struct DictationService {
    tx: mpsc::Sender<Msg>,
    join: Option<JoinHandle<()>>,
}

/// Appuis du raccourci de la dictée, donnés au service depuis un autre fil :
/// le texte dicté ainsi est tapé dans la fenêtre active.
#[derive(Clone)]
pub struct ShortcutSink(mpsc::Sender<Msg>);

impl ShortcutSink {
    pub fn press(&self) {
        let _ = self.0.send(Msg::Portal(PortalEvent::Pressed));
    }

    pub fn release(&self) {
        let _ = self.0.send(Msg::Portal(PortalEvent::Released));
    }
}

impl DictationService {
    /// Démarre la dictée (chargement du moteur), la frappe et la bulle.
    pub fn spawn(
        pw: SharedPw,
        settings: DictationSettings,
        key: Option<String>,
        events: mpsc::Sender<ServiceEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let tx_loop = tx.clone();
        let join = std::thread::Builder::new()
            .name("service-dictee".into())
            .spawn(move || run(pw, settings, key, &tx_loop, &rx, &events, &*notify))
            .expect("création du thread de la dictée");
        Self {
            tx,
            join: Some(join),
        }
    }

    /// Où envoyer les appuis du raccourci.
    pub fn shortcut_sink(&self) -> ShortcutSink {
        ShortcutSink(self.tx.clone())
    }

    pub fn trial_press(&self) {
        let _ = self.tx.send(Msg::TrialPress);
    }

    pub fn trial_release(&self) {
        let _ = self.tx.send(Msg::TrialRelease);
    }

    /// Demande l'autorisation de frappe sans rien taper.
    pub fn authorize(&self) {
        let _ = self.tx.send(Msg::Authorize);
    }

    /// Réglages ou clé changés (moteur rechargé seulement si nécessaire).
    pub fn reconfigure(&self, settings: DictationSettings, key: Option<String>) {
        let _ = self.tx.send(Msg::Reconfigure(Box::new(settings), key));
    }

    /// Un modèle a été téléchargé ou supprimé.
    pub fn models_changed(&self) {
        let _ = self.tx.send(Msg::ModelsChanged);
    }
}

impl Drop for DictationService {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(join) = self.join.take() {
            join_within(join, Duration::from_secs(3));
        }
    }
}

/// Relaie les événements d'une source dans la boucle du service.
fn forward<T: Send + 'static>(rx: mpsc::Receiver<T>, tx: mpsc::Sender<Msg>, wrap: fn(T) -> Msg) {
    std::thread::spawn(move || {
        for event in rx {
            if tx.send(wrap(event)).is_err() {
                return;
            }
        }
    });
}

fn start_dictation(
    pw: &SharedPw,
    settings: DictationSettings,
    key: Option<String>,
    tx: &mpsc::Sender<Msg>,
) -> Dictation {
    let (dtx, drx) = mpsc::channel();
    forward(drx, tx.clone(), Msg::Dictation);
    Dictation::spawn(pw.clone(), settings, key, dtx, Arc::new(|| {}))
}

/// Ordre de la bulle pour un événement de la dictée.
pub fn bubble_order(event: &DictationEvent) -> Option<Order> {
    Some(match event {
        DictationEvent::Listening => Order::Listen,
        DictationEvent::Level(l) => Order::Level(*l),
        DictationEvent::Transcribing => Order::Transcribe,
        DictationEvent::Correcting => Order::Correct,
        DictationEvent::Translating => Order::Translate,
        DictationEvent::Done(o) if o.text.is_empty() => Order::Nothing,
        DictationEvent::Done(o) if matches!(o.translation, TranslationResult::Skipped(_)) => {
            Order::Error(tr!("dictation_service.not_translated").into())
        }
        DictationEvent::Done(_) => Order::Hide,
        DictationEvent::Failed(e) => Order::Error(e.clone()),
        DictationEvent::Ready { .. } | DictationEvent::Notice(_) => return None,
    })
}

/// Ce que la bulle doit dire de la frappe. Elle ne prend pas la place d'une
/// dictée en cours : le message attend sa fin.
#[derive(Default)]
struct TypingNotice {
    /// Appui, écoute ou travail en cours.
    busy: bool,
    waiting: bool,
}

impl TypingNotice {
    fn message() -> Order {
        Order::Error(tr!("bubble.not_all_typed").into())
    }

    fn pressed(&mut self) {
        self.busy = true;
    }

    /// Ordre à donner à la bulle pour cet ordre de la dictée.
    fn dictation(&mut self, order: Order) -> Order {
        self.busy = matches!(
            order,
            Order::Listen | Order::Level(_) | Order::Transcribe | Order::Correct | Order::Translate
        );
        if !self.busy && std::mem::take(&mut self.waiting) {
            return Self::message();
        }
        order
    }

    /// La frappe a perdu du texte : quoi montrer tout de suite, s'il y a lieu.
    fn typing_lost_text(&mut self) -> Option<Order> {
        self.waiting = self.busy;
        (!self.busy).then(Self::message)
    }
}

fn run(
    pw: SharedPw,
    settings: DictationSettings,
    key: Option<String>,
    tx: &mpsc::Sender<Msg>,
    rx: &mpsc::Receiver<Msg>,
    events: &mpsc::Sender<ServiceEvent>,
    notify: &dyn Fn(),
) {
    let show = |event: ServiceEvent| {
        let _ = events.send(event);
        notify();
    };
    let dictation = start_dictation(&pw, settings, key, tx);
    let (ptx, prx) = mpsc::channel();
    forward(prx, tx.clone(), Msg::Portal);
    // Frappe seulement : le raccourci est déclaré par l'appli (`crate::shortcuts`).
    let portal = Portal::spawn(false, ptx, Arc::new(|| {}));
    let mut bubble = match BubbleProcess::spawn() {
        Ok(bubble) => Some(bubble),
        Err(e) => {
            show(ServiceEvent::NoBubble(e));
            None
        }
    };
    let mut notice = TypingNotice::default();
    let mut tell = |order: &Order| {
        if let Some(b) = &mut bubble
            && !b.send(order)
        {
            bubble = None;
            show(ServiceEvent::NoBubble(
                crate::i18n::tr!("dictation_service.the_bubble_stopped").into(),
            ));
        }
    };
    for msg in rx {
        match msg {
            Msg::TrialPress => dictation.press(),
            Msg::TrialRelease => dictation.release(),
            Msg::Authorize => portal.authorize(),
            Msg::Reconfigure(settings, key) => dictation.update(*settings, key),
            Msg::ModelsChanged => dictation.models_changed(),
            Msg::Quit => break,
            Msg::Portal(event) => {
                match &event {
                    PortalEvent::Pressed => {
                        notice.pressed();
                        dictation.press_to_type();
                    }
                    PortalEvent::Released => dictation.release(),
                    PortalEvent::TypeFailed { .. } => {
                        if let Some(order) = notice.typing_lost_text() {
                            tell(&order);
                        }
                    }
                    PortalEvent::Typed { missing, .. } if !missing.is_empty() => {
                        if let Some(order) = notice.typing_lost_text() {
                            tell(&order);
                        }
                    }
                    _ => {}
                }
                show(ServiceEvent::Portal(event));
            }
            Msg::Dictation(event) => {
                if let Some(order) = bubble_order(&event) {
                    tell(&notice.dictation(order));
                }
                if let DictationEvent::Done(outcome) = &event
                    && outcome.to_type
                    && !outcome.text.is_empty()
                {
                    portal.type_text(&outcome.text);
                }
                show(ServiceEvent::Dictation(event));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le texte perdu se dit tout de suite, ou après la dictée qui l'a coupé.
    #[test]
    fn lost_text_is_told_once_the_bubble_is_free() {
        let mut notice = TypingNotice::default();
        assert!(notice.typing_lost_text().is_some());
        notice.pressed();
        assert!(notice.typing_lost_text().is_none());
        assert_eq!(notice.dictation(Order::Listen), Order::Listen);
        assert_eq!(notice.dictation(Order::Transcribe), Order::Transcribe);
        assert_eq!(notice.dictation(Order::Hide), TypingNotice::message());
        assert_eq!(notice.dictation(Order::Hide), Order::Hide);
    }
}
