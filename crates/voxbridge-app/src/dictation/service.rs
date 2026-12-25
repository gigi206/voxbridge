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
use crate::guarded::crash_of;
use crate::i18n::tr;

use super::portal::{Portal, PortalEvent};
use super::{
    AppProfile, Dictation, DictationEvent, DictationSettings, TranslationResult, Update, focus,
    join_within,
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
    Reconfigure(Box<Update>),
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
            .spawn(move || {
                let work = || run(pw, settings, key, &tx_loop, &rx, &events, &*notify);
                if let Some(message) = crash_of(work) {
                    let _ = events.send(ServiceEvent::Dictation(DictationEvent::Stopped(message)));
                    notify();
                }
            })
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
    pub fn reconfigure(&self, update: Update) {
        let _ = self.tx.send(Msg::Reconfigure(Box::new(update)));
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

/// La dictée du service, et de quoi la relancer après un plantage.
struct Running<'a> {
    pw: SharedPw,
    tx: &'a mpsc::Sender<Msg>,
    settings: DictationSettings,
    key: Option<String>,
    dictation: Dictation,
    /// Elle a planté : son fil n'écoute plus rien.
    crashed: bool,
    /// Un appui ne serait écouté qu'une fois le moteur chargé : la bulle le
    /// dit.
    loading: bool,
}

impl<'a> Running<'a> {
    fn start(
        pw: SharedPw,
        settings: DictationSettings,
        key: Option<String>,
        tx: &'a mpsc::Sender<Msg>,
    ) -> Self {
        Self {
            dictation: start_dictation(&pw, settings.clone(), key.clone(), tx),
            pw,
            tx,
            settings,
            key,
            crashed: false,
            loading: true,
        }
    }

    /// La dictée, relancée si elle a planté. À la demande seulement : une
    /// dictée qui plante en chargeant ne se relance pas sans fin.
    fn awake(&mut self) -> &Dictation {
        if self.crashed {
            let (settings, key) = (self.settings.clone(), self.key.clone());
            *self = Self::start(self.pw.clone(), settings, key, self.tx);
        }
        &self.dictation
    }

    fn update(&mut self, update: Box<Update>) {
        self.settings = update.settings.clone();
        self.key.clone_from(&update.key);
        if self.crashed {
            self.awake();
        } else {
            self.dictation.update(update);
        }
    }

    fn heard(&mut self, event: &DictationEvent) {
        match event {
            DictationEvent::Loading => self.loading = true,
            DictationEvent::Ready { .. } | DictationEvent::Failed(_) => self.loading = false,
            DictationEvent::Stopped(_) => (self.loading, self.crashed) = (false, true),
            _ => {}
        }
    }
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

/// Rien n'a été écrit dans l'appli visée : le texte va au presse-papiers (par
/// `put`), et le message le dit. Écrit en partie, il y ferait un doublon au
/// collage. Vrai s'il y est.
fn keep_in_clipboard(
    event: &mut PortalEvent,
    put: impl FnOnce(&str) -> Result<(), String>,
) -> bool {
    let PortalEvent::TypeFailed {
        why,
        text,
        untouched: true,
    } = event
    else {
        return false;
    };
    if put(text).is_err() {
        return false;
    }
    let error = std::mem::take(why);
    *why = tr!("dictation_service.copied_instead");
    true
}

/// Ordre de la bulle pour un événement de la dictée.
pub fn bubble_order(event: &DictationEvent) -> Option<Order> {
    Some(match event {
        DictationEvent::Listening => Order::Listen,
        DictationEvent::Level(l) => Order::Level(*l),
        DictationEvent::Transcribing => Order::Transcribe,
        DictationEvent::Correcting => Order::Correct,
        DictationEvent::Translating => Order::Translate,
        // Le texte n'est pas entier, ou rien n'a pu être entendu.
        DictationEvent::Done(o) if o.mic_lost => Order::Error(tr!("bubble.mic_lost").into()),
        DictationEvent::Done(o) if o.text.is_empty() => Order::Nothing,
        DictationEvent::Done(o) if matches!(o.translation, TranslationResult::Skipped(_)) => {
            Order::Error(tr!("dictation_service.not_translated").into())
        }
        DictationEvent::Done(o) if o.deliver == Some(DictationOutput::Copy) => Order::Copied,
        DictationEvent::Done(_) => Order::Hide,
        DictationEvent::Failed(e) | DictationEvent::Stopped(e) => Order::Error(e.clone()),
        DictationEvent::Ignored => Order::Error(tr!("bubble.not_ready").into()),
        DictationEvent::Loading | DictationEvent::Ready { .. } | DictationEvent::Notice(_) => {
            return None;
        }
    })
}

/// Ce que la bulle doit dire de la frappe. Elle ne prend pas la place d'une
/// dictée en cours : le message attend sa fin.
#[derive(Default)]
struct TypingNotice {
    /// Appui, écoute ou travail en cours.
    busy: bool,
    waiting: Option<Order>,
}

impl TypingNotice {
    fn pressed(&mut self) {
        self.busy = true;
    }

    /// Ordre à donner à la bulle pour cet ordre de la dictée.
    fn dictation(&mut self, order: Order) -> Order {
        self.busy = matches!(
            order,
            Order::Listen | Order::Level(_) | Order::Transcribe | Order::Correct | Order::Translate
        );
        if !self.busy
            && let Some(waiting) = self.waiting.take()
        {
            return waiting;
        }
        order
    }

    /// La frappe a perdu du texte, `message` le dit : quoi montrer tout de
    /// suite, s'il y a lieu.
    fn typing_lost_text(&mut self, message: &str) -> Option<Order> {
        let message = Order::Error(message.to_owned());
        if self.busy {
            self.waiting = Some(message);
            None
        } else {
            self.waiting = None;
            Some(message)
        }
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
    let mut dictation = Running::start(pw, settings, key, tx);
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
            Msg::TrialPress => dictation.awake().press(),
            Msg::TrialRelease => dictation.dictation.release(),
            Msg::Authorize => portal.authorize(),
            Msg::Reconfigure(update) => dictation.update(update),
            Msg::ModelsChanged => dictation.awake().models_changed(),
            Msg::Quit => break,
            Msg::Portal(mut event) => {
                let copied = keep_in_clipboard(&mut event, |text| copy(&mut clipboard, text));
                match &event {
                    PortalEvent::Pressed => {
                        notice.pressed();
                        let profile = profile_here(&dictation.settings);
                        dictation.awake().press_to_deliver(profile);
                        if dictation.loading {
                            tell(&Order::Load);
                        }
                    }
                    PortalEvent::Released => dictation.dictation.release(),
                    PortalEvent::PressedAgain => {
                        let profile = profile_here(&dictation.settings);
                        // Sinon c'est un relâchement : rien ne commence.
                        let trigger = profile
                            .as_ref()
                            .map_or(dictation.settings.trigger, |p| p.settings.trigger);
                        let starts = trigger == DictationTrigger::HandsFree;
                        dictation.awake().press_again(profile);
                        if starts {
                            notice.pressed();
                            if dictation.loading {
                                tell(&Order::Load);
                            }
                        }
                    }
                    PortalEvent::TypeFailed { .. } => {
                        let message = if copied {
                            tr!("bubble.not_typed_copied")
                        } else {
                            tr!("bubble.not_all_typed")
                        };
                        if let Some(order) = notice.typing_lost_text(message) {
                            tell(&order);
                        }
                    }
                    PortalEvent::Typed { missing, .. } if !missing.is_empty() => {
                        if let Some(order) = notice.typing_lost_text(tr!("bubble.not_all_typed")) {
                            tell(&order);
                        }
                    }
                    _ => {}
                }
                show(ServiceEvent::Portal(event));
            }
            Msg::Dictation(event) => {
                dictation.heard(&event);
                // Le texte est remis avant que la bulle ne le dise.
                let delivered = match &event {
                    DictationEvent::Done(o) if !o.text.is_empty() => match o.deliver {
                        Some(DictationOutput::Type) => {
                            portal.type_text(&o.text, o.said);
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
    use std::time::Instant;

    use voxbridge_core::catalog::{self, Activity};
    use voxbridge_core::config::AppConfig;

    use crate::dictation::{CorrectionResult, Outcome, Said};

    /// Le texte ne va au presse-papiers que si rien n'a été écrit ; le
    /// message ne le dit que s'il y est.
    #[test]
    fn only_text_never_typed_goes_to_the_clipboard() {
        let failed = |untouched| PortalEvent::TypeFailed {
            why: "refus".into(),
            text: "bonjour".into(),
            untouched,
        };
        let why = |event: &PortalEvent| match event {
            PortalEvent::TypeFailed { why, .. } => why.clone(),
            _ => unreachable!(),
        };
        let mut put = Vec::new();
        let mut event = failed(true);
        assert!(keep_in_clipboard(&mut event, |text| {
            put.push(text.to_owned());
            Ok(())
        }));
        assert_eq!(put, ["bonjour"]);
        assert!(why(&event).starts_with("refus\n"), "{}", why(&event));
        // Frappe entamée : rien n'est copié.
        let mut event = failed(false);
        assert!(!keep_in_clipboard(&mut event, |_| panic!("rien à copier")));
        assert_eq!(why(&event), "refus");
        // Copie en échec : le message d'origine reste.
        let mut event = failed(true);
        assert!(!keep_in_clipboard(&mut event, |_| Err("occupé".into())));
        assert_eq!(why(&event), "refus");
    }

    /// Le texte perdu se dit tout de suite, ou après la dictée qui l'a coupé.
    #[test]
    fn lost_text_is_told_once_the_bubble_is_free() {
        let mut notice = TypingNotice::default();
        let told = Order::Error("perdu".into());
        assert_eq!(notice.typing_lost_text("perdu"), Some(told.clone()));
        notice.pressed();
        assert_eq!(notice.typing_lost_text("perdu"), None);
        assert_eq!(notice.dictation(Order::Listen), Order::Listen);
        assert_eq!(notice.dictation(Order::Transcribe), Order::Transcribe);
        assert_eq!(notice.dictation(Order::Hide), told);
        assert_eq!(notice.dictation(Order::Hide), Order::Hide);
    }

    fn outcome(text: &str, deliver: Option<DictationOutput>) -> Outcome {
        let now = Instant::now();
        Outcome {
            text: text.into(),
            engine: "essai".into(),
            speech: Duration::from_secs(1),
            after_release: Duration::from_millis(100),
            correction: CorrectionResult::NotAsked,
            translation: TranslationResult::NotAsked,
            said: Said {
                opened: now,
                ended: now,
            },
            mic_lost: false,
            mic_delay: None,
            deliver,
            profile: None,
        }
    }

    fn done(text: &str, deliver: Option<DictationOutput>) -> DictationEvent {
        DictationEvent::Done(outcome(text, deliver))
    }

    /// Micro parti en route : la bulle le dit, que quelque chose ait été
    /// entendu ou non.
    #[test]
    fn the_bubble_says_when_the_microphone_was_lost() {
        for text in ["", "bonjour"] {
            let lost = DictationEvent::Done(Outcome {
                mic_lost: true,
                ..outcome(text, Some(DictationOutput::Copy))
            });
            let said = bubble_order(&lost);
            assert_eq!(said, Some(Order::Error(tr!("bubble.mic_lost").into())));
        }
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
        // Un appui fait pendant un chargement a montré « Chargement… » : la
        // bulle ne reste pas dessus.
        let ignored = bubble_order(&DictationEvent::Ignored);
        assert!(matches!(ignored, Some(Order::Error(_))));
    }

    /// Une dictée qui a planté repart à l'appui suivant, avec les réglages du
    /// moment.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn a_crashed_dictation_starts_again() {
        let pw = voxbridge_audio_pw::PwThread::spawn().unwrap();
        let cfg = AppConfig::default();
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
        let mut settings = DictationSettings::new(&cfg, &chain);
        (settings.listen, settings.relays) = (None, Vec::new());
        let (tx, rx) = mpsc::channel();
        let next = || match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Msg::Dictation(event)) => event,
            _ => panic!("rien de la dictée"),
        };
        let pw = Arc::new(std::sync::Mutex::new(pw));
        let mut running = Running::start(pw, settings.clone(), None, &tx);
        // Aucun moteur choisi : le chargement échoue aussitôt.
        assert_eq!(next(), DictationEvent::Loading);
        let failed = next();
        running.heard(&failed);
        assert!(!running.loading);
        running.awake();
        assert!(rx.try_recv().is_err(), "relancée sans avoir planté");
        running.heard(&DictationEvent::Stopped("essai".into()));
        settings.smart = !settings.smart;
        running.update(Box::new(Update {
            settings: settings.clone(),
            key: None,
            reread: false,
        }));
        assert!(running.loading && !running.crashed);
        assert_eq!(running.settings, settings);
        assert_eq!((next(), next()), (DictationEvent::Loading, failed));
    }
}
