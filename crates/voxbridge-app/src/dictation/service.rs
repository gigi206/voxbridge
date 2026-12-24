//! Service de dictée : reconnaissance, frappe et bulle reliées dans un thread
//! à part ; les appuis du raccourci lui arrivent de la session des raccourcis
//! de l'appli ([`ShortcutSink`], `crate::shortcuts`). La fenêtre n'est plus
//! redessinée quand elle est réduite ou cachée sous Wayland : la dictée ne
//! doit pas dépendre d'elle, qui ne fait qu'afficher les événements.

use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;
use voxbridge_core::config::{DictationOutput, DictationTrigger};

use crate::bubble::{BubbleProcess, Order};
use crate::flows::SharedPw;
use crate::i18n::tr;

use super::portal::{Portal, PortalEvent};
use super::{
    AppProfile, Dictation, DictationEvent, DictationSettings, TranslationResult, focus, join_within,
};

/// Événement montré par la fenêtre.
#[derive(Debug, Clone, PartialEq)]
pub enum ServiceEvent {
    Dictation(DictationEvent),
    Portal(PortalEvent),
    /// Bulle indisponible (pas de XWayland…).
    NoBubble(String),
    /// Le texte du raccourci est dans le presse-papiers.
    Copied {
        chars: usize,
    },
    /// Il n'a pas pu y être mis : `text` est à montrer.
    NotCopied {
        why: String,
        text: String,
    },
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

    pub fn press_again(&self) {
        let _ = self.0.send(Msg::Portal(PortalEvent::PressedAgain));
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

/// Met `text` dans le presse-papiers. Il reste ouvert tant que la dictée
/// tourne : ici, celui qui copie sert le texte à qui le colle.
fn copy(board: &mut Option<arboard::Clipboard>, text: &str) -> Result<(), String> {
    let done = match board {
        Some(open) => open.set_text(text),
        None => arboard::Clipboard::new().and_then(|open| board.insert(open).set_text(text)),
    };
    if done.is_err() {
        *board = None;
    }
    done.map_err(|e| e.to_string())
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
        DictationEvent::Done(o) if o.deliver == Some(DictationOutput::Copy) => Order::Copied,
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

/// Le profil de l'application active. Le bus n'est lu que si une application
/// a un profil.
fn profile_here(settings: &DictationSettings) -> Option<AppProfile> {
    if settings.per_app.is_empty() {
        return None;
    }
    settings.profile_for(&focus::active()?)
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
    let mut current = settings.clone();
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
    let mut clipboard = None;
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
            Msg::Reconfigure(settings, key) => {
                current = (*settings).clone();
                dictation.update(*settings, key);
            }
            Msg::ModelsChanged => dictation.models_changed(),
            Msg::Quit => break,
            Msg::Portal(event) => {
                match &event {
                    PortalEvent::Pressed => {
                        notice.pressed();
                        dictation.press_to_deliver(profile_here(&current));
                    }
                    PortalEvent::Released => dictation.release(),
                    PortalEvent::PressedAgain => {
                        let profile = profile_here(&current);
                        // Sinon c'est un relâchement : rien ne commence.
                        let trigger = profile
                            .as_ref()
                            .map_or(current.trigger, |p| p.settings.trigger);
                        if trigger == DictationTrigger::HandsFree {
                            notice.pressed();
                        }
                        dictation.press_again(profile);
                    }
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
                // Le texte est remis avant que la bulle ne le dise.
                let delivered = match &event {
                    DictationEvent::Done(o) if !o.text.is_empty() => match o.deliver {
                        Some(DictationOutput::Type) => {
                            portal.type_text(&o.text);
                            None
                        }
                        Some(DictationOutput::Copy) => Some(match copy(&mut clipboard, &o.text) {
                            Ok(()) => ServiceEvent::Copied {
                                chars: o.text.chars().count(),
                            },
                            Err(e) => ServiceEvent::NotCopied {
                                why: tr!("dictation_service.not_copied", error = e),
                                text: o.text.clone(),
                            },
                        }),
                        None => None,
                    },
                    _ => None,
                };
                let order = match &delivered {
                    Some(ServiceEvent::NotCopied { why, .. }) => Some(Order::Error(why.clone())),
                    _ => bubble_order(&event),
                };
                if let Some(order) = order {
                    tell(&notice.dictation(order));
                }
                show(ServiceEvent::Dictation(event));
                if let Some(delivered) = delivered {
                    show(delivered);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use crate::dictation::{CorrectionResult, Outcome};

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

    fn done(text: &str, deliver: Option<DictationOutput>) -> DictationEvent {
        DictationEvent::Done(Outcome {
            text: text.into(),
            engine: "essai".into(),
            speech: Duration::from_secs(1),
            after_release: Duration::from_millis(100),
            correction: CorrectionResult::NotAsked,
            translation: TranslationResult::NotAsked,
            mic_delay: None,
            deliver,
            profile: None,
        })
    }

    /// La bulle ne dit « copié » que pour un texte à copier ; tapé ou
    /// seulement montré, elle se cache ; vide, rien n'a été entendu.
    #[test]
    fn the_bubble_says_when_the_text_was_copied() {
        let copy = Some(DictationOutput::Copy);
        assert_eq!(bubble_order(&done("bonjour", copy)), Some(Order::Copied));
        let typed = Some(DictationOutput::Type);
        assert_eq!(bubble_order(&done("bonjour", typed)), Some(Order::Hide));
        assert_eq!(bubble_order(&done("bonjour", None)), Some(Order::Hide));
        assert_eq!(bubble_order(&done("", copy)), Some(Order::Nothing));
    }
}
