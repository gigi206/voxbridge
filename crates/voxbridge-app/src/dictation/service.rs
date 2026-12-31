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
    AppProfile, Dictation, DictationEvent, DictationSettings, Said, TranslationResult, Update,
    focus, join_within,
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

    /// Sans moteur : les appuis (vrai) et relâchements d'essai reçus depuis
    /// la dernière lecture.
    #[cfg(test)]
    pub fn recorded() -> (Self, impl Fn() -> Vec<bool>) {
        let (tx, rx) = mpsc::channel();
        let read = move || {
            let pressed = |msg| match msg {
                Msg::TrialPress => Some(true),
                Msg::TrialRelease => Some(false),
                _ => None,
            };
            rx.try_iter().filter_map(pressed).collect()
        };
        (Self { tx, join: None }, read)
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

/// Par où sort le texte dicté, et la bulle qui dit où il en est.
trait Outlets {
    /// Tape `text`, dit à `said`, dans la fenêtre active.
    fn type_text(&mut self, text: &str, said: Said);
    /// Demande l'autorisation de frappe sans rien taper.
    fn authorize(&mut self);
    /// Met `text` dans le presse-papiers.
    fn copy(&mut self, text: &str) -> Result<(), String>;
    /// Montre `order` dans la bulle ; faux la fois où elle ne répond plus.
    fn tell(&mut self, order: &Order) -> bool;
}

/// Ceux de la session.
struct Desktop {
    portal: Portal,
    bubble: Option<BubbleProcess>,
    /// Reste ouvert tant que la dictée tourne : ici, celui qui copie sert le
    /// texte à qui le colle.
    clipboard: Option<arboard::Clipboard>,
}

impl Outlets for Desktop {
    fn type_text(&mut self, text: &str, said: Said) {
        self.portal.type_text(text, said);
    }

    fn authorize(&mut self) {
        self.portal.authorize();
    }

    fn copy(&mut self, text: &str) -> Result<(), String> {
        let done = match &mut self.clipboard {
            Some(open) => open.set_text(text),
            None => arboard::Clipboard::new()
                .and_then(|open| self.clipboard.insert(open).set_text(text)),
        };
        if done.is_err() {
            self.clipboard = None;
        }
        done.map_err(|e| e.to_string())
    }

    fn tell(&mut self, order: &Order) -> bool {
        let stopped = self.bubble.take_if(|b| !b.send(order));
        stopped.is_none()
    }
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
        DictationEvent::Done(o) => match o.gap {
            Some(gap) => Order::Error(gap.in_short().into()),
            None if o.text.is_empty() => Order::Nothing,
            None if matches!(o.translation, TranslationResult::Skipped(_)) => {
                Order::Error(tr!("dictation_service.not_translated").into())
            }
            None if o.deliver == Some(DictationOutput::Copy) => Order::Copied,
            None => Order::Hide,
        },
        DictationEvent::Failed(e) | DictationEvent::Stopped(e) => Order::Error(e.clone()),
        DictationEvent::Ignored => Order::Error(tr!("bubble.not_ready").into()),
        DictationEvent::Loading
        | DictationEvent::Ready { .. }
        | DictationEvent::Notice(_)
        | DictationEvent::AlreadyStopped => return None,
    })
}

/// Ce que la bulle doit dire de la frappe. Elle ne prend pas la place d'une
/// dictée en cours : le message attend sa fin.
#[derive(Default)]
struct TypingNotice {
    /// Un appui, dont on ne sait pas encore ce qui suit.
    pressed: bool,
    /// Cet appui a montré « Chargement… ».
    loading: bool,
    /// Écoute ou travail en cours.
    working: bool,
    waiting: Option<Order>,
}

impl TypingNotice {
    /// Un appui, le moteur prêt ou non : quoi montrer tout de suite.
    fn pressed(&mut self, loading: bool) -> Option<Order> {
        (self.pressed, self.loading) = (true, loading);
        loading.then_some(Order::Load)
    }

    /// Rien ne suit l'appui : ce qui l'attendait, à montrer, ou plus rien.
    fn nothing_follows(&mut self) -> Option<Order> {
        self.pressed = false;
        let loading = std::mem::take(&mut self.loading);
        if self.working {
            return None;
        }
        self.waiting.take().or(loading.then_some(Order::Hide))
    }

    /// Ordre à donner à la bulle pour cet ordre de la dictée.
    fn dictation(&mut self, order: Order) -> Order {
        (self.pressed, self.loading) = (false, false);
        self.working = matches!(
            order,
            Order::Listen | Order::Level(_) | Order::Transcribe | Order::Correct | Order::Translate
        );
        if !self.working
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
        if self.pressed || self.working {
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
    let dictation = Running::start(pw, settings, key, tx);
    let (ptx, prx) = mpsc::channel();
    forward(prx, tx.clone(), Msg::Portal);
    // Frappe seulement : le raccourci est déclaré par l'appli (`crate::shortcuts`).
    let portal = Portal::spawn(false, ptx, Arc::new(|| {}));
    let bubble = BubbleProcess::spawn()
        .map_err(|e| show(ServiceEvent::NoBubble(e)))
        .ok();
    let desktop = Desktop {
        portal,
        bubble,
        clipboard: None,
    };
    serve(dictation, desktop, rx, show);
}

/// Suit les messages jusqu'à l'arrêt : les appuis vont à `dictation`, ses
/// textes à `outlets`, et la fenêtre voit tout passer (`show`).
fn serve(
    mut dictation: Running,
    mut outlets: impl Outlets,
    rx: &mpsc::Receiver<Msg>,
    show: impl Fn(ServiceEvent),
) {
    let mut notice = TypingNotice::default();
    let tell = |outlets: &mut dyn Outlets, order: &Order| {
        if !outlets.tell(order) {
            let stopped = tr!("dictation_service.the_bubble_stopped");
            show(ServiceEvent::NoBubble(stopped.into()));
        }
    };
    for msg in rx {
        match msg {
            Msg::TrialPress => dictation.awake().press(),
            Msg::TrialRelease => dictation.dictation.release(),
            Msg::Authorize => outlets.authorize(),
            Msg::Reconfigure(update) => dictation.update(update),
            Msg::ModelsChanged => dictation.awake().models_changed(),
            Msg::Quit => break,
            Msg::Portal(mut event) => {
                let copied = keep_in_clipboard(&mut event, |text| outlets.copy(text));
                match &event {
                    PortalEvent::Pressed => {
                        let profile = profile_here(&dictation.settings);
                        dictation.awake().press_to_deliver(profile);
                        if let Some(order) = notice.pressed(dictation.loading) {
                            tell(&mut outlets, &order);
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
                        if starts && let Some(order) = notice.pressed(dictation.loading) {
                            tell(&mut outlets, &order);
                        }
                    }
                    PortalEvent::TypeFailed { .. } => {
                        let message = if copied {
                            tr!("bubble.not_typed_copied")
                        } else {
                            tr!("bubble.not_all_typed")
                        };
                        if let Some(order) = notice.typing_lost_text(message) {
                            tell(&mut outlets, &order);
                        }
                    }
                    PortalEvent::Typed { missing, .. } if !missing.is_empty() => {
                        if let Some(order) = notice.typing_lost_text(tr!("bubble.not_all_typed")) {
                            tell(&mut outlets, &order);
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
                            outlets.type_text(&o.text, o.said);
                            None
                        }
                        Some(DictationOutput::Copy) => Some(match outlets.copy(&o.text) {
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
                let order = match (&delivered, &event) {
                    (Some(ServiceEvent::NotCopied { why, .. }), _) => {
                        Some(notice.dictation(Order::Error(why.clone())))
                    }
                    (_, DictationEvent::AlreadyStopped) => notice.nothing_follows(),
                    _ => bubble_order(&event).map(|order| notice.dictation(order)),
                };
                if let Some(order) = order {
                    tell(&mut outlets, &order);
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
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Instant;

    use voxbridge_audio_pw::PwThread;
    use voxbridge_core::catalog::{self, Activity};
    use voxbridge_core::config::AppConfig;

    use crate::dictation::{CorrectionResult, Gap, Outcome};

    /// Ce qui est sorti du service d'essai, dans l'ordre.
    #[derive(Debug, PartialEq)]
    enum Out {
        Typed(String),
        Copied(String),
        Authorized,
        Told(Order),
        Shown(Box<ServiceEvent>),
    }
    use Out::{Authorized, Copied, Shown, Told, Typed};

    fn shown(event: ServiceEvent) -> Out {
        Shown(Box::new(event))
    }

    /// Ni clavier, ni presse-papiers, ni bulle : un relevé.
    #[derive(Clone, Default)]
    struct Record {
        out: Rc<RefCell<Vec<Out>>>,
        clipboard_busy: bool,
        bubble_gone: bool,
    }

    impl Record {
        fn keep(&self, out: Out) {
            self.out.borrow_mut().push(out);
        }
    }

    impl Outlets for Record {
        fn type_text(&mut self, text: &str, _said: Said) {
            self.keep(Typed(text.into()));
        }

        fn authorize(&mut self) {
            self.keep(Authorized);
        }

        fn copy(&mut self, text: &str) -> Result<(), String> {
            if self.clipboard_busy {
                return Err("occupé".into());
            }
            self.keep(Copied(text.into()));
            Ok(())
        }

        fn tell(&mut self, order: &Order) -> bool {
            self.keep(Told(order.clone()));
            !self.bubble_gone
        }
    }

    /// Réglages d'une dictée sans moteur : elle échoue en se chargeant.
    fn no_engine() -> DictationSettings {
        let cfg = AppConfig::default();
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
        DictationSettings {
            listen: None,
            relays: Vec::new(),
            ..DictationSettings::new(&cfg, &chain)
        }
    }

    fn silent() -> SharedPw {
        Arc::new(std::sync::Mutex::new(PwThread::lost()))
    }

    /// Ce qui sort d'un service qui reçoit ces messages.
    fn served(record: Record, settings: DictationSettings, messages: Vec<Msg>) -> Vec<Out> {
        let (tx, rx) = mpsc::channel();
        messages.into_iter().for_each(|m| tx.send(m).unwrap());
        drop(tx);
        // Ce que dit la dictée elle-même reste à part.
        let (own, _heard) = mpsc::channel();
        let dictation = Running::start(silent(), settings, None, &own);
        let show = record.clone();
        serve(dictation, record.clone(), &rx, |event| {
            show.keep(shown(event));
        });
        record.out.take()
    }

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
        notice.pressed(false);
        assert_eq!(notice.typing_lost_text("perdu"), None);
        assert_eq!(notice.dictation(Order::Listen), Order::Listen);
        assert_eq!(notice.dictation(Order::Transcribe), Order::Transcribe);
        assert_eq!(notice.dictation(Order::Hide), told);
        assert_eq!(notice.dictation(Order::Hide), Order::Hide);
        // L'appui n'a rien ouvert : tout de suite, sauf pendant un travail.
        notice.pressed(false);
        assert_eq!(notice.nothing_follows(), None);
        notice.pressed(false);
        assert_eq!(notice.typing_lost_text("perdu"), None);
        assert_eq!(notice.nothing_follows(), Some(told.clone()));
        notice.dictation(Order::Transcribe);
        assert_eq!(notice.typing_lost_text("perdu"), None);
        notice.pressed(false);
        assert_eq!(notice.nothing_follows(), None);
        assert_eq!(notice.dictation(Order::Hide), told);
        // Pas de « Chargement… » pour un appui que rien ne suit.
        assert_eq!(notice.pressed(true), Some(Order::Load));
        assert_eq!(notice.nothing_follows(), Some(Order::Hide));
        assert_eq!(notice.nothing_follows(), None);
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
            gap: None,
            mic_delay: None,
            deliver,
            profile: None,
        }
    }

    fn done(text: &str, deliver: Option<DictationOutput>) -> DictationEvent {
        DictationEvent::Done(outcome(text, deliver))
    }

    /// Micro parti en route, ordinateur en retard : la bulle le dit, que
    /// quelque chose ait été entendu ou non.
    #[test]
    fn the_bubble_says_when_sound_is_missing() {
        for text in ["", "bonjour"] {
            for gap in [Gap::MicLost, Gap::TooSlow] {
                let done = DictationEvent::Done(Outcome {
                    gap: Some(gap),
                    ..outcome(text, Some(DictationOutput::Copy))
                });
                let said = Order::Error(gap.in_short().into());
                assert_eq!(bubble_order(&done), Some(said));
            }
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

    /// Chaque texte va où l'appui l'a demandé avant que la bulle ne le dise ;
    /// celui d'un essai de la page, ou vide, ne va nulle part.
    #[test]
    fn a_text_goes_where_it_was_asked() {
        let (typed, copied) = (Some(DictationOutput::Type), Some(DictationOutput::Copy));
        let seen = |event: &DictationEvent| shown(ServiceEvent::Dictation(event.clone()));
        let of = |record: Record, event: &DictationEvent| {
            served(record, no_engine(), vec![Msg::Dictation(event.clone())])
        };
        let event = done("tapé", typed);
        assert_eq!(
            of(Record::default(), &event),
            [Typed("tapé".into()), Told(Order::Hide), seen(&event)]
        );
        let event = done("copié", copied);
        assert_eq!(
            of(Record::default(), &event),
            [
                Copied("copié".into()),
                Told(Order::Copied),
                seen(&event),
                shown(ServiceEvent::Copied { chars: 5 }),
            ]
        );
        // Presse-papiers pris : le texte est montré, et la bulle dit pourquoi.
        let busy = Record {
            clipboard_busy: true,
            ..Record::default()
        };
        let why = tr!("dictation_service.not_copied", error = "occupé");
        assert_eq!(
            of(busy, &event),
            [
                Told(Order::Error(why.clone())),
                seen(&event),
                shown(ServiceEvent::NotCopied {
                    why,
                    text: "copié".into(),
                }),
            ]
        );
        let event = done("essai", None);
        assert_eq!(
            of(Record::default(), &event),
            [Told(Order::Hide), seen(&event)]
        );
        let event = done("", typed);
        assert_eq!(
            of(Record::default(), &event),
            [Told(Order::Nothing), seen(&event)]
        );
    }

    /// Un texte que le clavier n'a pas pris est gardé dans le presse-papiers ;
    /// une bulle qui s'est arrêtée le dit à la fenêtre.
    #[test]
    fn a_text_never_typed_is_kept_and_told() {
        let failed = |why: String| PortalEvent::TypeFailed {
            why,
            text: "bonjour".into(),
            untouched: true,
        };
        let record = Record {
            bubble_gone: true,
            ..Record::default()
        };
        let messages = vec![Msg::Authorize, Msg::Portal(failed("refus".into()))];
        let stopped = tr!("dictation_service.the_bubble_stopped");
        let kept = tr!("dictation_service.copied_instead", error = "refus");
        assert_eq!(
            served(record, no_engine(), messages),
            [
                Authorized,
                Copied("bonjour".into()),
                Told(Order::Error(tr!("bubble.not_typed_copied").into())),
                shown(ServiceEvent::NoBubble(stopped.into())),
                shown(ServiceEvent::Portal(failed(kept))),
            ]
        );
        // Des lettres que le clavier n'a pas : dites aussi, sans rien copier.
        let typed = |missing: &[char]| {
            let event = PortalEvent::Typed {
                chars: 3,
                missing: missing.to_vec(),
                text: "abc".into(),
                took: Duration::ZERO,
            };
            let mut out = served(Record::default(), no_engine(), vec![Msg::Portal(event)]);
            out.pop();
            out
        };
        let lost = Order::Error(tr!("bubble.not_all_typed").into());
        assert_eq!(typed(&['ж']), [Told(lost)]);
        assert_eq!(typed(&[]), []);
    }

    /// Un appui pendant un chargement le montre, une fois prêt non ; enfoncé
    /// de nouveau, le raccourci n'ouvre une écoute qu'en mains libres.
    #[test]
    fn a_press_while_loading_is_shown() {
        let told = |trigger, messages| {
            let settings = DictationSettings {
                trigger,
                ..no_engine()
            };
            let mut out = served(Record::default(), settings, messages);
            out.retain(|o| matches!(o, Told(_)));
            out
        };
        let press = || Msg::Portal(PortalEvent::Pressed);
        let again = || Msg::Portal(PortalEvent::PressedAgain);
        let ready = Msg::Dictation(DictationEvent::Ready {
            engine: "essai".into(),
            load: Duration::ZERO,
        });
        let (hold, free) = (DictationTrigger::Hold, DictationTrigger::HandsFree);
        assert_eq!(told(hold, vec![press()]), [Told(Order::Load)]);
        assert_eq!(told(hold, vec![again()]), []);
        assert_eq!(told(free, vec![again()]), [Told(Order::Load)]);
        assert_eq!(told(free, vec![ready, press(), again()]), []);
    }

    /// Une dictée qui a planté repart à l'appui suivant, avec les réglages du
    /// moment.
    #[test]
    fn a_crashed_dictation_starts_again() {
        let mut settings = no_engine();
        let (tx, rx) = mpsc::channel();
        let next = || match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Msg::Dictation(event)) => event,
            _ => panic!("rien de la dictée"),
        };
        let mut running = Running::start(silent(), settings.clone(), None, &tx);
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
