//! Portails du bureau (xdg-desktop-portal, GNOME 50 vérifié au spike S-h §3
//! et §7) : raccourcis globaux de la dictée et de l'assistant
//! (GlobalShortcuts) et frappe du texte (RemoteDesktop, clavier seul,
//! autorisation mémorisée par jeton).
//!
//! Les deux raccourcis sont toujours déclarés ensemble : à chaque
//! déclaration, les Paramètres de GNOME récrivent la liste des raccourcis de
//! l'appli avec ceux de cette déclaration seulement
//! (`cc_keyboard_manager_store_global_shortcuts`, gnome-control-center, lu le
//! 2026-10-21) ; en déclarer un seul effacerait l'autre, touches choisies par
//! l'utilisateur comprises. Les raccourcis déjà connus sont repris sans
//! fenêtre de GNOME ; un nouveau en ouvre une.
//!
//! Le raccourci n'est transmis qu'à un processus lancé depuis son lanceur
//! (`io.github.voxbridge.desktop`, scope systemd `app-…io.github.voxbridge…`) ;
//! voir [`super::launcher`].

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use ashpd::desktop::remote_desktop::{DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::{PersistMode, ResponseError, Session};
use ashpd::enumflags2::BitFlags;
use futures_util::stream::{self, LocalBoxStream, SelectAll, select_all};
use futures_util::{Stream, StreamExt as _};
use tokio::sync::mpsc as tmpsc;
use voxbridge_core::sync::LockExt as _;
use zbus::proxy::{MethodFlags, OwnerChangedStream};
use zbus::zvariant::{self, OwnedObjectPath, serialized::Context};

use super::keymap::{Keymap, mostly_missing};
use super::{Said, key_names, launcher};
use crate::guarded::crash_of;
use crate::i18n::{stopped_unexpectedly, tr};
use crate::process::output_within;

/// Identifiant de l'appli déclaré par ce processus au portail en marche.
static REGISTERED: tokio::sync::Mutex<bool> = tokio::sync::Mutex::const_new(false);
/// Identifiant du raccourci (celui de l'essai du spike, déjà connu de GNOME).
const SHORTCUT_ID: &str = "dictee-espace";
fn typing_error(e: &ashpd::Error) -> String {
    tr!("dictation_portal.typing")
}

fn shortcut_description() -> &'static str {
    tr!("dictation_portal.voxbridge_dictation")
}
/// Ctrl+Alt+D est pris par « afficher le bureau » d'Ubuntu (spike S-h §7).
const PREFERRED_TRIGGER: &str = "CTRL+ALT+space";
/// Raccourci de l'assistant : un appui montre ce que je peux répondre.
const ASSISTANT_ID: &str = "assistant";
fn assistant_description() -> &'static str {
    tr!("dictation_portal.voxbridge_assistant_what_i_could_answer")
}
const ASSISTANT_TRIGGER: &str = "CTRL+ALT+a";
/// Pause après chaque touche relâchée pendant la frappe.
const KEY_GAP: Duration = Duration::from_millis(2);
/// Attente minimale entre le relâchement du raccourci et la première touche
/// tapée : Ctrl et Alt encore enfoncés s'ajouteraient aux touches tapées.
const TYPE_GUARD: Duration = Duration::from_millis(300);
/// Ouverture de session plus longue : une fenêtre d'autorisation a été
/// montrée (0,0 s avec le jeton, 9,5 s et 60 s avec la fenêtre au spike) et
/// le clavier n'est peut-être plus à la fenêtre visée : rien n'est tapé.
const DIALOG_SUSPECTED: Duration = Duration::from_millis(1500);
/// Contrôle du relâchement pendant l'appui.
const TICK: Duration = Duration::from_millis(20);
/// Appui le plus long sans répétition ni relâchement reçu : la dictée se dicte
/// touches tenues…
const MAX_HOLD: Duration = Duration::from_secs(300);
/// … un appui qui demande l'assistant, ou arrête la dictée, est bref.
const BRIEF_HOLD: Duration = Duration::from_secs(2);
/// Portail redémarré : attente avant de lui redonner les raccourcis…
const REOPEN_AFTER: Duration = Duration::from_millis(500);
/// … puis avant chaque nouvel essai s'il ne répond pas encore.
const REOPEN_RETRIES: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
];
/// GNOME, derrière le portail.
const GNOME_PORTAL: &str = "org.freedesktop.impl.portal.desktop.gnome";
/// Fermeture d'une session attendue au plus.
const CLOSE_LIMIT: Duration = Duration::from_millis(500);

/// Réponse de `gsettings` attendue au plus.
const GSETTINGS_LIMIT: Duration = Duration::from_secs(2);
/// Frappe en cours à la fin : temps laissé pour relâcher les touches et fermer
/// la session.
const QUIT_TYPING: Duration = Duration::from_millis(800);

/// Répétition des touches (réglages GNOME) : pendant l'appui, le portail
/// renvoie `Activated` à chaque répétition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyRepeat {
    pub enabled: bool,
    pub delay: Duration,
    pub interval: Duration,
}

impl Default for KeyRepeat {
    fn default() -> Self {
        Self {
            enabled: true,
            delay: Duration::from_millis(500),
            interval: Duration::from_millis(30),
        }
    }
}

impl KeyRepeat {
    /// Réglages de GNOME ; `None` s'ils ne se lisent pas.
    fn from_gnome() -> Option<Self> {
        let mut gsettings = voxbridge_paths::command("gsettings");
        gsettings.args(["list-recursively", "org.gnome.desktop.peripherals.keyboard"]);
        let out = output_within(&mut gsettings, GSETTINGS_LIMIT).ok()?;
        let read = String::from_utf8_lossy(&out.stdout);
        out.status.success().then(|| Self::parse(&read))
    }

    /// D'après `gsettings list-recursively` (« schéma clé valeur » par ligne) ;
    /// ce qui manque garde sa valeur par défaut.
    fn parse(settings: &str) -> Self {
        let get = |key: &str| {
            let mut lines = settings.lines().map(|l| l.splitn(3, ' ').skip(1));
            lines.find_map(|mut l| (l.next() == Some(key)).then(|| l.next())?)
        };
        let ms = |key: &str, default: Duration| {
            get(key)
                .and_then(|v| v.rsplit(' ').next()?.parse().ok())
                .map_or(default, Duration::from_millis)
        };
        let base = Self::default();
        Self {
            enabled: get("repeat").is_none_or(|v| v != "false"),
            delay: ms("delay", base.delay),
            interval: ms("repeat-interval", base.interval),
        }
    }

    /// Relit les réglages dans son fil ; ils arrivent par `tx`.
    fn refresh(tx: &tmpsc::UnboundedSender<Self>) {
        let tx = tx.clone();
        std::thread::spawn(move || {
            if let Some(read) = Self::from_gnome() {
                let _ = tx.send(read);
            }
        });
    }

    /// Silence après lequel la touche est tenue pour relâchée.
    fn gap(&self) -> Duration {
        (self.interval * 4).max(Duration::from_millis(120))
    }
}

/// Front du raccourci.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Press,
    Release,
}

/// Appui et relâchement du raccourci. `Deactivated` n'arrive pas toujours
/// (2 appuis sur 3 au spike) : la fin des répétitions vaut aussi relâchement,
/// et un appui plus court que le délai de répétition, sans répétition ni
/// `Deactivated`, se termine à ce délai. Répétition coupée, un second
/// `Activated` vaut relâchement.
#[derive(Debug)]
pub struct Trigger {
    pressed_at: Option<Instant>,
    last: Option<Instant>,
    repeats: bool,
    /// Répétition coupée : au-delà, la touche est tenue pour relâchée.
    longest: Duration,
}

impl Trigger {
    fn new(longest: Duration) -> Self {
        Self {
            pressed_at: None,
            last: None,
            repeats: false,
            longest,
        }
    }

    pub fn activated(&mut self, now: Instant, repeat: &KeyRepeat) -> Option<Edge> {
        self.last = Some(now);
        if self.pressed_at.is_none() {
            self.pressed_at = Some(now);
            self.repeats = false;
            Some(Edge::Press)
        } else if repeat.enabled {
            self.repeats = true;
            None
        } else {
            self.pressed_at = None;
            Some(Edge::Release)
        }
    }

    pub fn deactivated(&mut self) -> Option<Edge> {
        self.pressed_at.take().map(|_| Edge::Release)
    }

    pub fn tick(&mut self, now: Instant, repeat: &KeyRepeat) -> Option<Edge> {
        let (pressed_at, last) = (self.pressed_at?, self.last?);
        let released = if !repeat.enabled {
            now.duration_since(pressed_at) >= self.longest
        } else if self.repeats {
            now.duration_since(last) >= repeat.gap()
        } else {
            now.duration_since(pressed_at) >= repeat.delay + repeat.gap()
        };
        released.then(|| {
            self.pressed_at = None;
            Edge::Release
        })
    }
}

/// Touches des raccourcis, telles que GNOME les décrit ; `None` : raccourci
/// refusé.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Triggers {
    pub dictation: Option<String>,
    pub assistant: Option<String>,
}

impl Triggers {
    /// Touches de la dictée, à lire (« Ctrl+Alt+Espace »).
    pub fn dictation_keys(&self) -> Option<String> {
        key_names::readable(self.dictation.as_deref()?)
    }

    /// Celles de l'assistant.
    pub fn assistant_keys(&self) -> Option<String> {
        key_names::readable(self.assistant.as_deref()?)
    }

    fn of(shortcuts: &[ashpd::desktop::global_shortcuts::Shortcut]) -> Self {
        let find = |id: &str| {
            shortcuts
                .iter()
                .find(|s| s.id() == id)
                .map(|s| s.trigger_description().to_owned())
        };
        Self {
            dictation: find(SHORTCUT_ID),
            assistant: find(ASSISTANT_ID),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PortalEvent {
    /// Raccourcis déclarés, et leurs touches.
    ShortcutsReady(Triggers),
    /// Touches changées dans les Paramètres de GNOME.
    ShortcutsChanged(Triggers),
    /// Raccourcis indisponibles, et pourquoi.
    ShortcutUnavailable(String),
    /// Raccourci de la dictée enfoncé, relâché.
    Pressed,
    Released,
    /// Enfoncé de nouveau sans relâchement vu (répétition coupée).
    PressedAgain,
    /// Appui sur le raccourci de l'assistant.
    AssistantPressed,
    /// Texte tapé : ses caractères écrits ; `missing` : ceux que la
    /// disposition du clavier n'a pas.
    Typed {
        chars: usize,
        missing: Vec<char>,
        /// Le texte demandé, à garder s'il en manque.
        text: String,
        took: Duration,
    },
    /// La frappe de `text` a échoué ou s'est arrêtée en route.
    TypeFailed {
        why: String,
        text: String,
        /// Aucune touche n'est partie : rien n'est écrit dans l'appli visée.
        untouched: bool,
    },
    /// Autorisation de frappe : accordée (jeton enregistré) ou refusée.
    Authorization(Result<(), String>),
    Notice(String),
}

enum Cmd {
    Type(String, Said),
    Authorize,
    Quit,
}

/// Portails dans leur propre thread (runtime tokio, une seule connexion D-Bus
/// enregistrée sous l'identifiant de l'appli).
pub struct Portal {
    tx: tmpsc::UnboundedSender<Cmd>,
    join: Option<JoinHandle<()>>,
    send: Arc<dyn Fn(PortalEvent) + Send + Sync>,
    /// Textes confiés au fil dont le sort n'est pas dit, du plus ancien au
    /// dernier : planté, il ne les a pas perdus.
    entrusted: Arc<Mutex<VecDeque<String>>>,
}

impl Portal {
    /// `shortcut` : déclare les raccourcis (dictée et assistant) et en suit
    /// les appuis ; une seule session à la fois par processus (les touches
    /// ne se partagent pas).
    pub fn spawn(
        shortcut: bool,
        events: mpsc::Sender<PortalEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (tx, rx) = tmpsc::unbounded_channel();
        let send: Arc<dyn Fn(PortalEvent) + Send + Sync> = Arc::new(move |event| {
            let _ = events.send(event);
            notify();
        });
        let entrusted = Arc::new(Mutex::new(VecDeque::new()));
        let (told, texts) = (send.clone(), entrusted.clone());
        let join = std::thread::Builder::new()
            .name("portails".into())
            .spawn(move || {
                let send = |event| {
                    if let PortalEvent::Typed { .. } | PortalEvent::TypeFailed { .. } = event {
                        texts.locked().pop_front();
                    }
                    told(event);
                };
                let work = || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_time()
                        .build();
                    match runtime {
                        Ok(runtime) => runtime.block_on(run(shortcut, rx, &send)),
                        Err(e) => send(PortalEvent::ShortcutUnavailable(e.to_string())),
                    }
                };
                match told_if_crashed(work, &texts, &*told) {
                    Some(why) if shortcut => told(PortalEvent::ShortcutUnavailable(why)),
                    // Une demande d'autorisation peut attendre sa réponse.
                    Some(why) => told(PortalEvent::Authorization(Err(why))),
                    None => {}
                }
            })
            .expect("création du thread des portails");
        Self {
            tx,
            join: Some(join),
            send,
            entrusted,
        }
    }

    /// Tape `text`, dit à `said`, dans la fenêtre active.
    pub fn type_text(&self, text: &str, said: Said) {
        // Gardé sous le même verrou : dit perdu une fois, par l'un ou l'autre.
        let mut entrusted = self.entrusted.locked();
        if self.tx.send(Cmd::Type(text.to_owned(), said)).is_ok() {
            entrusted.push_back(text.to_owned());
            return;
        }
        drop(entrusted);
        (self.send)(never_typed(stopped_unexpectedly(), text.to_owned(), true));
    }

    /// Demande l'autorisation de frappe (fenêtre de GNOME la première fois)
    /// sans rien taper.
    pub fn authorize(&self) {
        if self.tx.send(Cmd::Authorize).is_err() {
            let why = stopped_unexpectedly().to_owned();
            (self.send)(PortalEvent::Authorization(Err(why)));
        }
    }
}

/// Texte confié à un fil planté.
fn never_typed(why: &str, text: String, untouched: bool) -> PortalEvent {
    PortalEvent::TypeFailed {
        why: why.to_owned(),
        text,
        untouched,
    }
}

/// Fait `work` ; planté, dit chaque texte de `entrusted` (confié, sans que son
/// sort soit dit), puis rend la cause. Le premier était peut-être tapé en
/// partie.
fn told_if_crashed(
    work: impl FnOnce(),
    entrusted: &Mutex<VecDeque<String>>,
    told: &dyn Fn(PortalEvent),
) -> Option<String> {
    let why = crash_of(work)?;
    let texts = std::mem::take(&mut *entrusted.locked());
    for (i, text) in texts.into_iter().enumerate() {
        told(never_typed(&why, text, i > 0));
    }
    Some(why)
}

/// Une autorisation de frappe a déjà été accordée (jeton enregistré).
pub fn authorized() -> bool {
    token_path().is_some_and(|p| read_token(&p).is_some())
}

impl Drop for Portal {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(join) = self.join.take() {
            // Une fenêtre d'autorisation peut rester ouverte : pas d'attente sans fin.
            super::join_within(join, Duration::from_secs(1));
        }
    }
}

/// Raccourci tenu ou non, commun aux sessions du processus : celle qui tape
/// n'est pas celle qui écoute les raccourcis. Ses Ctrl et Alt tenus feraient
/// des raccourcis des lettres tapées.
#[derive(Debug, Clone, Copy)]
struct Hands {
    /// Dernier appui, s'il est encore tenu.
    held_since: Option<Instant>,
    /// Le relâchement se voit toujours (touches répétées).
    sees_release: bool,
    released_at: Option<Instant>,
}

impl Hands {
    const FREE: Self = Self {
        held_since: None,
        sees_release: true,
        released_at: None,
    };

    fn set(&mut self, held_since: Option<Instant>, sees_release: bool, now: Instant) {
        if self.held_since.is_some() && held_since.is_none() {
            self.released_at = Some(now);
        }
        self.held_since = held_since;
        self.sees_release = sees_release;
    }

    /// Un raccourci est tenu, à `now`, pendant que se tape un texte dit à
    /// `said`. Quand un relâchement peut se perdre, les appuis qui ont donné
    /// ce texte ne retiennent pas la frappe [`MAX_HOLD`] : celui qui a ouvert
    /// le micro est fini ; celui qui l'a arrêté tient peut-être encore Ctrl
    /// et Alt, un instant.
    fn hold(&self, said: Said, now: Instant) -> bool {
        self.held_since.is_some_and(|since| {
            let stopped_it = since > said.opened && since <= said.ended;
            self.sees_release
                || since > said.ended
                || (stopped_it && now.saturating_duration_since(since) < BRIEF_HOLD)
        })
    }

    /// Temps à laisser avant de commencer à taper.
    fn before_typing(&self, said: Said, now: Instant) -> Option<Duration> {
        if self.hold(said, now) {
            return Some(TICK);
        }
        let until = self.released_at? + TYPE_GUARD;
        (now < until).then(|| until - now)
    }
}

static HANDS: Mutex<Hands> = Mutex::new(Hands::FREE);

/// Attend `future`, qui peut dépendre d'une réponse à une fenêtre de GNOME,
/// sans cesser d'écouter les commandes : `None` si `Quit` arrive avant. Les
/// autres commandes sont gardées pour la suite, dans l'ordre.
async fn unless_quit<T>(
    future: impl Future<Output = T>,
    rx: &mut tmpsc::UnboundedReceiver<Cmd>,
    later: &mut VecDeque<Cmd>,
) -> Option<T> {
    let mut future = std::pin::pin!(future);
    loop {
        tokio::select! {
            done = &mut future => return Some(done),
            cmd = rx.recv() => match cmd {
                Some(Cmd::Quit) | None => return None,
                Some(cmd) => later.push_back(cmd),
            },
        }
    }
}

/// Se fait connaître des portails sous le nom du lanceur. L'identifiant doit
/// être déclaré avant tout autre appel aux portails (qui arrive pendant la
/// déclaration l'attend), et seulement si son lanceur existe (sinon « App info
/// not found »). Une seule fois par portail : ashpd garde une connexion D-Bus
/// pour tout le processus, et le portail refuse une seconde déclaration
/// (« Connection already associated with an application ID », vu le
/// 2026-10-16 après un redémarrage du service).
pub(crate) async fn register_app() -> ashpd::Result<()> {
    if !launcher::installed() {
        return Ok(());
    }
    let mut registered = REGISTERED.lock().await;
    if *registered {
        return Ok(());
    }
    if let Ok(id) = launcher::APP_ID.try_into() {
        match ashpd::register_host_app(id).await {
            Err(e) if !e.to_string().contains("already associated") => return Err(e),
            _ => {}
        }
    }
    *registered = true;
    Ok(())
}

async fn run(shortcut: bool, rx: tmpsc::UnboundedReceiver<Cmd>, send: &dyn Fn(PortalEvent)) {
    let mut session = None;
    serve(shortcut, rx, send, &mut session).await;
    close(&mut session).await;
}

/// Sert les commandes et suit les raccourcis jusqu'à `Quit` ; leur session
/// reste dans `session`, à fermer.
async fn serve(
    shortcut: bool,
    mut rx: tmpsc::UnboundedReceiver<Cmd>,
    send: &dyn Fn(PortalEvent),
    session: &mut Option<Rc<ShortcutSession>>,
) {
    // Commandes arrivées pendant une attente.
    let mut later = VecDeque::new();
    match unless_quit(register_app(), &mut rx, &mut later).await {
        None => return,
        Some(Ok(())) => {}
        Some(Err(e)) => send(PortalEvent::Notice(tr!(
            "dictation_portal.registering_the_app"
        ))),
    }
    let ready = |declared: Result<(Triggers, Signals), String>| match declared {
        Ok((triggers, signals)) => {
            send(PortalEvent::ShortcutsReady(triggers));
            signals
        }
        Err(e) => {
            send(PortalEvent::ShortcutUnavailable(e));
            SelectAll::new()
        }
    };
    let mut signals = SelectAll::new();
    if shortcut {
        let Some(declared) = unless_quit(declare(session, &[]), &mut rx, &mut later).await else {
            return;
        };
        signals = ready(declared);
    }
    let mut repeat = KeyRepeat::default();
    // Relus à chaque appui, avant qu'ils servent : ils changent dans les
    // Paramètres de GNOME.
    let (repeat_tx, mut repeat_rx) = tmpsc::unbounded_channel();
    if shortcut {
        KeyRepeat::refresh(&repeat_tx);
    }
    let mut trigger = Trigger::new(MAX_HOLD);
    // Raccourci de l'assistant : seul l'appui compte (répétitions ignorées).
    let mut assistant = Trigger::new(BRIEF_HOLD);
    let edge = |e: Option<Edge>| match e {
        Some(Edge::Press) => send(PortalEvent::Pressed),
        Some(Edge::Release) => send(PortalEvent::Released),
        None => {}
    };
    // Texte tapé à part : les raccourcis sont vus pendant la frappe.
    let mut waiting = VecDeque::new();
    let state = Typing::default();
    let mut typing: Option<Pin<Box<dyn Future<Output = ()> + '_>>> = None;
    loop {
        if typing.is_none()
            && let Some((text, said)) = waiting.pop_front()
        {
            typing = Some(Box::pin(deliver(text, said, send, &state)));
        }
        let held_since = trigger.pressed_at.max(assistant.pressed_at);
        if shortcut {
            let now = Instant::now();
            HANDS.locked().set(held_since, repeat.enabled, now);
        }
        tokio::select! {
            cmd = async {
                match later.pop_front() {
                    Some(cmd) => Some(cmd),
                    None => rx.recv().await,
                }
            } => match cmd {
                Some(Cmd::Authorize) => {
                    let Some(done) = unless_quit(authorize(&send), &mut rx, &mut later).await
                    else {
                        break;
                    };
                    send(PortalEvent::Authorization(done));
                }
                Some(Cmd::Type(text, said)) => waiting.push_back((text, said)),
                Some(Cmd::Quit) | None => break,
            },
            () = async { typing.as_mut().expect("frappe en cours").await }, if typing.is_some() => {
                typing = None;
            }
            Some(read) = repeat_rx.recv() => repeat = read,
            Some(signal) = signals.next() => match signal {
                Signal::Activated(id) => {
                    let now = Instant::now();
                    if held_since.is_none() {
                        KeyRepeat::refresh(&repeat_tx);
                    }
                    if id == SHORTCUT_ID {
                        match trigger.activated(now, &repeat) {
                            // Ce que ce nouvel appui veut dire dépend de la
                            // façon de dicter.
                            Some(Edge::Release) => send(PortalEvent::PressedAgain),
                            e => edge(e),
                        }
                    } else if id == ASSISTANT_ID
                        // Répétition coupée : chaque `Activated` est un appui.
                        && (assistant.activated(now, &repeat) == Some(Edge::Press)
                            || !repeat.enabled)
                    {
                        send(PortalEvent::AssistantPressed);
                    }
                }
                Signal::Deactivated(id) => {
                    if id == SHORTCUT_ID {
                        edge(trigger.deactivated());
                    } else if id == ASSISTANT_ID {
                        assistant.deactivated();
                    }
                }
                Signal::Changed(triggers) => send(PortalEvent::ShortcutsChanged(triggers)),
                // Plus aucun appui ne viendra : celui qui durait est fini.
                Signal::Closed => {
                    edge(trigger.deactivated());
                    assistant.deactivated();
                    *session = None;
                    send(PortalEvent::ShortcutUnavailable(
                        tr!("dictation_portal.shortcuts_closed").into(),
                    ));
                }
                Signal::PortalChanged => {
                    edge(trigger.deactivated());
                    assistant.deactivated();
                    let again = declare_again(session);
                    let Some(declared) = unless_quit(again, &mut rx, &mut later).await else {
                        break;
                    };
                    signals = ready(declared);
                }
            },
            () = tokio::time::sleep(TICK), if held_since.is_some() => {
                let now = Instant::now();
                edge(trigger.tick(now, &repeat));
                assistant.tick(now, &repeat);
            }
        }
    }
    // Session de frappe ouverte : les touches relâchées et la session fermée
    // avant de partir. Une fenêtre de GNOME encore ouverte n'est pas attendue.
    if let Some(typing) = typing
        && state.open.get()
    {
        state.stop.set(true);
        let _ = tokio::time::timeout(QUIT_TYPING, typing).await;
    }
}

/// Ce que le portail annonce des raccourcis déclarés.
enum Signal {
    Activated(String),
    Deactivated(String),
    /// Touches changées dans les Paramètres de GNOME.
    Changed(Triggers),
    /// GNOME a fermé leur session.
    Closed,
    /// Le portail, ou GNOME derrière lui, s'est arrêté ou a redémarré : plus
    /// aucun appui n'arrive.
    PortalChanged,
}

type ShortcutSession = Session<GlobalShortcuts>;
type Signals = SelectAll<LocalBoxStream<'static, Signal>>;

/// Ferme la session des raccourcis. Abandonnée, elle resterait ouverte et ses
/// touches prises : ashpd garde sa connexion D-Bus jusqu'à la fin du
/// processus.
async fn close(session: &mut Option<Rc<ShortcutSession>>) {
    if let Some(session) = session.take() {
        let _ = tokio::time::timeout(CLOSE_LIMIT, session.close()).await;
    }
}

fn shortcut_error(e: ashpd::Error) -> String {
    tr!("dictation_portal.global_shortcut")
}

/// Déclare les raccourcis ; leur session va dans `slot`, à fermer quand elle
/// ne sert plus (refusés, elle l'est déjà). `retries` : attentes avant de
/// s'adresser de nouveau à un portail qui ne répond pas ; ce que GNOME
/// refuse, lui, ne se redemande pas.
async fn declare(
    slot: &mut Option<Rc<ShortcutSession>>,
    retries: &[Duration],
) -> Result<(Triggers, Signals), String> {
    let mut retries = retries.iter();
    let (proxy, session, signals) = loop {
        match (open_shortcuts().await, retries.next()) {
            (Ok(opened), _) => break opened,
            (Err(e), None) => return Err(e),
            (Err(_), Some(&wait)) => tokio::time::sleep(wait).await,
        }
    };
    let declared = bind(&proxy, slot.insert(session)).await;
    if declared.is_err() {
        close(slot).await;
    }
    Ok((declared?, signals))
}

/// Les redonne au portail qui a redémarré. GNOME, derrière lui, garde la
/// session d'avant et ses touches : la nouvelle ne recevrait aucun appui tant
/// que l'autre reste (vu sur GNOME 50, bureau d'essai, 2026-12-25).
async fn declare_again(
    slot: &mut Option<Rc<ShortcutSession>>,
) -> Result<(Triggers, Signals), String> {
    tokio::time::sleep(REOPEN_AFTER).await;
    // Le nouveau ne connaît pas encore voxbridge.
    *REGISTERED.lock().await = false;
    let _ = register_app().await;
    if let Some(old) = slot.clone() {
        close(slot).await;
        let _ = tokio::time::timeout(CLOSE_LIMIT, close_behind(&old)).await;
    }
    declare(slot, &REOPEN_RETRIES).await
}

/// Ferme `session` chez GNOME même : le portail redémarré ne la connaît plus.
async fn close_behind(session: &ShortcutSession) -> zbus::Result<()> {
    // ashpd ne donne pas son chemin, mais l'écrit.
    let written = zvariant::to_bytes(Context::new_dbus(zvariant::LE, 0), session)?;
    let (path, _) = written.deserialize::<OwnedObjectPath>()?;
    let bus = zbus::Connection::session().await?;
    let interface = "org.freedesktop.impl.portal.Session";
    let session = zbus::Proxy::new(&bus, GNOME_PORTAL, path, interface).await?;
    let flags = MethodFlags::NoAutoStart.into();
    session
        .call_with_flags::<_, _, ()>("Close", flags, &())
        .await?;
    Ok(())
}

/// Suit GNOME derrière le portail, sur la connexion `bus`.
async fn watch_gnome(bus: &zbus::Connection) -> zbus::Result<OwnerChangedStream<'static>> {
    let path = "/org/freedesktop/portal/desktop";
    let interface = "org.freedesktop.impl.portal.GlobalShortcuts";
    zbus::Proxy::new_owned(bus.clone(), GNOME_PORTAL, path, interface)
        .await?
        .receive_owner_changed()
        .await
}

type Opened = (GlobalShortcuts, Rc<ShortcutSession>, Signals);

/// Ouvre une session de raccourcis, sans raccourci encore.
async fn open_shortcuts() -> Result<Opened, String> {
    if !launcher::installed() {
        return Err(tr!("dictation_portal.no_launcher_voxbridge_isnt_in_the").into());
    }
    if !launcher::in_app_scope() {
        return Err(tr!("dictation_portal.opened_outside_the_menu").into());
    }
    // Un échec se dit par ce qui suit : sans ce nom, rien ne s'ouvre.
    let _ = register_app().await;
    let e = shortcut_error;
    let proxy = GlobalShortcuts::new().await.map_err(e)?;
    let activated = proxy.receive_activated().await.map_err(e)?;
    let deactivated = proxy.receive_deactivated().await.map_err(e)?;
    let changed = proxy.receive_shortcuts_changed().await.map_err(e)?;
    let portal = proxy.receive_owner_changed().await;
    let portal = portal.map_err(|err| e(err.into()))?;
    let gnome = watch_gnome(proxy.connection()).await;
    let gnome = gnome.map_err(|err| e(err.into()))?;
    let session = proxy.create_session(Default::default()).await.map_err(e)?;
    let session = Rc::new(session);
    let closed = closing(session.clone());
    let signals = select_all([
        activated
            .map(|a| Signal::Activated(a.shortcut_id().to_owned()))
            .boxed_local(),
        deactivated
            .map(|d| Signal::Deactivated(d.shortcut_id().to_owned()))
            .boxed_local(),
        changed
            .map(|c| Signal::Changed(Triggers::of(c.shortcuts())))
            .boxed_local(),
        portal.map(|_| Signal::PortalChanged).boxed_local(),
        gnome.map(|_| Signal::PortalChanged).boxed_local(),
        stream::once(closed).boxed_local(),
    ]);
    Ok((proxy, session, signals))
}

/// Attend que GNOME ferme `session`.
async fn closing(session: Rc<ShortcutSession>) -> Signal {
    match session.receive_closed().await {
        Ok(mut closed) => {
            closed.next().await;
            Signal::Closed
        }
        Err(_) => std::future::pending().await,
    }
}

/// Y met les deux raccourcis, toujours ensemble (voir l'en-tête du module), et
/// rend les touches que GNOME leur donne.
async fn bind(proxy: &GlobalShortcuts, session: &ShortcutSession) -> Result<Triggers, String> {
    let wanted = [
        NewShortcut::new(SHORTCUT_ID, shortcut_description()).preferred_trigger(PREFERRED_TRIGGER),
        NewShortcut::new(ASSISTANT_ID, assistant_description())
            .preferred_trigger(ASSISTANT_TRIGGER),
    ];
    let bound = proxy
        .bind_shortcuts(session, &wanted, None, Default::default())
        .await
        .map_err(shortcut_error)?
        .response()
        .map_err(shortcut_error)?;
    let triggers = Triggers::of(bound.shortcuts());
    if triggers == Triggers::default() {
        return Err(tr!("dictation_portal.shortcuts_refused").into());
    }
    Ok(triggers)
}

/// Jeton de l'autorisation de frappe (renouvelé à chaque session).
fn token_path() -> Option<PathBuf> {
    voxbridge_paths::state_file("remote-desktop.token")
}

/// Le jeton gardé ; aucun si le fichier est vide (disque plein).
fn read_token(path: &Path) -> Option<String> {
    let token = std::fs::read_to_string(path).ok()?;
    (!token.trim().is_empty()).then_some(token)
}

fn save_token(path: &Path, token: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(token.as_bytes())
}

type KeyboardSession = (
    RemoteDesktop,
    ashpd::desktop::Session<RemoteDesktop>,
    Duration,
);

/// Session clavier ouverte (jeton relu, puis renouvelé) et durée de
/// l'ouverture (longue si GNOME a montré sa fenêtre d'autorisation).
async fn open_keyboard(send: &impl Fn(PortalEvent)) -> Result<KeyboardSession, String> {
    let e = |e: ashpd::Error| typing_error(&e);
    let opened = Instant::now();
    let proxy = RemoteDesktop::new().await.map_err(e)?;
    // Ouvrir l'accès a parlé au portail : il est déjà lancé, et un changement
    // est un redémarrage.
    let restarts = proxy.receive_owner_changed().await;
    let restarts = restarts.map_err(|err| e(err.into()))?;
    let session = answered(ask_keyboard(&proxy, send), restarts).await?;
    Ok((proxy, session, opened.elapsed()))
}

/// Ce que rend `asked`, sauf si le portail redémarre (`restarts`) : la réponse
/// ne viendrait jamais.
async fn answered<T>(
    asked: impl Future<Output = Result<T, String>>,
    mut restarts: impl Stream + Unpin,
) -> Result<T, String> {
    tokio::select! {
        biased;
        done = asked => done,
        _ = restarts.next() => Err(tr!("dictation_portal.portal_restarted").into()),
    }
}

/// Les demandes au portail, dont celle qui montre la fenêtre de GNOME.
async fn ask_keyboard(
    proxy: &RemoteDesktop,
    send: &impl Fn(PortalEvent),
) -> Result<Session<RemoteDesktop>, String> {
    let e = |e: ashpd::Error| typing_error(&e);
    let token_file = token_path();
    let token = token_file.as_deref().and_then(read_token);
    // Le jeton ne vaut plus rien : la page ne dit plus « Frappe autorisée ».
    let forget = || {
        if let Some(path) = &token_file {
            let _ = std::fs::remove_file(path);
        }
    };
    let session = proxy.create_session(Default::default()).await.map_err(e)?;
    proxy
        .select_devices(
            &session,
            SelectDevicesOptions::default()
                .set_devices(BitFlags::from(DeviceType::Keyboard))
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(token.as_deref()),
        )
        .await
        .map_err(e)?;
    let started = match proxy.start(&session, None, Default::default()).await {
        Ok(request) => request.response().map_err(|err| {
            if matches!(err, ashpd::Error::Response(ResponseError::Cancelled)) {
                forget();
            }
            tr!("dictation_portal.typing_not_allowed")
        }),
        Err(err) => Err(e(err)),
    };
    let started = match started {
        Ok(started) => started,
        Err(err) => {
            let _ = session.close().await;
            return Err(err);
        }
    };
    if !started.devices().contains(DeviceType::Keyboard) {
        forget();
        let _ = session.close().await;
        return Err(tr!("dictation_portal.keyboard_not_allowed_for_typing").into());
    }
    let Some(new) = started.restore_token() else {
        // Accordée pour cette fois ; l'ancien jeton a servi.
        forget();
        return Ok(session);
    };
    if let Some(path) = &token_file
        && let Err(e) = save_token(path, new)
    {
        forget();
        // Sans lui, GNOME redemandera l'autorisation et rien ne sera tapé.
        send(PortalEvent::Notice(tr!(
            "dictation_portal.typing_permission_not_kept",
            e = voxbridge_core::i18n::io_reason(&e)
        )));
    }
    Ok(session)
}

/// Autorisation donnée à l'avance (bouton de la page Dictée) : rien n'est tapé.
async fn authorize(send: &impl Fn(PortalEvent)) -> Result<(), String> {
    let (_proxy, session, _) = open_keyboard(send).await?;
    let _ = session.close().await;
    Ok(())
}

/// Où en est la frappe en cours, pour l'arrêt.
#[derive(Default)]
struct Typing {
    /// La session clavier est ouverte : l'abandonner la laisserait ouverte,
    /// touches comprises. Avant, elle peut attendre la fenêtre de GNOME.
    open: Cell<bool>,
    /// On part : plus aucune touche.
    stop: Cell<bool>,
}

/// Tape `text` et dit ce qu'il en est.
async fn deliver(text: String, said: Said, send: &dyn Fn(PortalEvent), state: &Typing) {
    let t = Instant::now();
    let done = type_text(&text, said, &send, state).await;
    state.open.set(false);
    // Arrêtée parce qu'on part : personne à qui le dire.
    if state.stop.get() {
        return;
    }
    match done {
        Ok((chars, missing)) => send(PortalEvent::Typed {
            chars,
            missing,
            text,
            took: t.elapsed(),
        }),
        Err(Failed { why, untouched }) => send(PortalEvent::TypeFailed {
            why,
            text,
            untouched,
        }),
    }
}

/// Frappe qui n'a pas abouti.
#[derive(Debug, PartialEq, Eq)]
struct Failed {
    why: String,
    /// Aucune touche n'est partie.
    untouched: bool,
}

/// Échec avant la première touche.
impl From<String> for Failed {
    fn from(why: String) -> Self {
        Self {
            why,
            untouched: true,
        }
    }
}

/// Session RemoteDesktop le temps de taper (l'icône de GNOME n'est affichée
/// que pendant ce temps), fermée ensuite. Rend le nombre de caractères écrits
/// et ceux que le clavier n'a pas.
async fn type_text(
    text: &str,
    said: Said,
    send: &impl Fn(PortalEvent),
    state: &Typing,
) -> Result<(usize, Vec<char>), Failed> {
    let keymap = Keymap::load().await?;
    let (events, missing) = keymap.events(text);
    if mostly_missing(text, &missing) {
        return Err(Failed::from(
            tr!("dictation_portal.not_on_the_keyboard").to_owned(),
        ));
    }
    let chars = text.chars().count() - missing.len();
    if events.is_empty() {
        return Ok((chars, missing));
    }
    let (proxy, session, took) = open_keyboard(send).await?;
    state.open.set(true);
    if took >= DIALOG_SUSPECTED {
        let _ = session.close().await;
        send(PortalEvent::Authorization(Ok(())));
        return Err(Failed::from(
            tr!("dictation_portal.typing_allowed_but_nothing_typed").to_owned(),
        ));
    }
    while !state.stop.get() {
        let wait = HANDS.locked().before_typing(said, Instant::now());
        let Some(wait) = wait else { break };
        tokio::time::sleep(wait).await;
    }
    let keyboard = PortalKeyboard {
        proxy: &proxy,
        session: &session,
    };
    let halt = || {
        // Nouvel appui : rien d'autre ne doit être tapé. La fin de l'appui
        // ne se voit pas sûrement après des touches virtuelles : pas de
        // reprise.
        (state.stop.get() || HANDS.locked().hold(said, Instant::now()))
            .then(|| tr!("dictation_portal.typing_stopped_by_the_shortcut").to_owned())
    };
    let result = send_keys(&keyboard, &events, |sent| keymap.restore_caps(sent), halt).await;
    let _ = session.close().await;
    result.map(|()| (chars, missing))
}

/// Clavier d'une session ouverte.
trait Keyboard {
    async fn key(&self, code: u32, pressed: bool) -> Result<(), String>;
}

struct PortalKeyboard<'a> {
    proxy: &'a RemoteDesktop,
    session: &'a ashpd::desktop::Session<RemoteDesktop>,
}

impl Keyboard for PortalKeyboard<'_> {
    async fn key(&self, code: u32, pressed: bool) -> Result<(), String> {
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        self.proxy
            .notify_keyboard_keycode(self.session, code as i32, state, Default::default())
            .await
            .map_err(|e| typing_error(&e))
    }
}

/// Envoie `events` tant que `halt` ne l'arrête pas (il dit pourquoi). Ensuite,
/// quoi qu'il arrive, rien ne reste enfoncé (AltGr, Maj) et Verr. Maj revient
/// comme il était (`restore`, d'après ce qui est parti).
async fn send_keys(
    keyboard: &impl Keyboard,
    events: &[(u32, bool)],
    restore: impl Fn(&[(u32, bool)]) -> Vec<(u32, bool)>,
    halt: impl Fn() -> Option<String>,
) -> Result<(), Failed> {
    let mut down: Vec<u32> = Vec::new();
    let mut result = Ok(());
    let mut sent = 0;
    for &(code, pressed) in events {
        if let Some(why) = halt() {
            result = Err(why);
            break;
        }
        if let Err(e) = keyboard.key(code, pressed).await {
            result = Err(e);
            break;
        }
        sent += 1;
        if pressed {
            down.push(code);
        } else {
            down.retain(|&c| c != code);
            tokio::time::sleep(KEY_GAP).await;
        }
    }
    let released = down.into_iter().rev().map(|code| (code, false));
    for (code, pressed) in released.chain(restore(&events[..sent])) {
        let _ = keyboard.key(code, pressed).await;
    }
    result.map_err(|why| Failed {
        why,
        untouched: sent == 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fenêtre de GNOME sans réponse : quitter n'attend pas, le reste est
    /// gardé.
    #[tokio::test]
    async fn quitting_does_not_wait_for_an_unanswered_window() {
        let (tx, mut rx) = tmpsc::unbounded_channel();
        let mut later = VecDeque::new();
        let _ = tx.send(Cmd::Type("bonjour".into(), said(Instant::now(), 0)));
        let _ = tx.send(Cmd::Quit);
        let never = std::future::pending::<()>();
        assert_eq!(unless_quit(never, &mut rx, &mut later).await, None);
        assert!(matches!(later.pop_front(), Some(Cmd::Type(t, _)) if t == "bonjour"));
        // Réponse arrivée : rendue, rien n'est perdu.
        assert_eq!(unless_quit(async { 7 }, &mut rx, &mut later).await, Some(7));
    }

    /// « Frappe autorisée » demande un jeton : un fichier vidé par un disque
    /// plein n'en est pas un.
    #[test]
    fn an_empty_token_is_no_permission() {
        let dir = std::env::temp_dir().join(format!("voxbridge-jeton-{}", std::process::id()));
        let path = dir.join("voxbridge/remote-desktop.token");
        assert_eq!(read_token(&path), None);
        save_token(&path, "jeton").unwrap();
        assert_eq!(read_token(&path).as_deref(), Some("jeton"));
        save_token(&path, "").unwrap();
        assert!(path.is_file());
        assert_eq!(read_token(&path), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Portail redémarré pendant la demande : elle échoue au lieu d'attendre
    /// sans fin ; une réponse déjà là compte.
    #[tokio::test]
    async fn a_restarted_portal_ends_the_request() {
        let restarted = || stream::once(std::future::ready(()));
        let never = std::future::pending::<Result<u8, String>>();
        let ended = tokio::time::timeout(ms(1000), answered(never, restarted())).await;
        assert!(matches!(ended, Ok(Err(_))));
        let ready = std::future::ready(Ok(7));
        assert_eq!(answered(ready, restarted()).await, Ok(7));
    }

    /// Fil des portails planté : le texte à taper et la demande d'autorisation
    /// reviennent, ils ne partent pas dans le vide.
    #[test]
    fn nothing_is_lost_in_a_dead_thread() {
        let (events, told) = mpsc::channel();
        let portal = Portal {
            tx: tmpsc::unbounded_channel().0,
            join: None,
            send: Arc::new(move |event| events.send(event).unwrap()),
            entrusted: Arc::default(),
        };
        portal.type_text("bonjour", said(Instant::now(), 0));
        portal.authorize();
        assert!(matches!(
            told.recv(),
            Ok(PortalEvent::TypeFailed { text, untouched: true, .. }) if text == "bonjour"
        ));
        assert!(matches!(
            told.recv(),
            Ok(PortalEvent::Authorization(Err(_)))
        ));
        assert!(portal.entrusted.locked().is_empty());
    }

    /// Planté en pleine frappe : le texte entamé et ceux qui attendaient sont
    /// dits, une fois chacun ; seuls ces derniers iront au presse-papiers.
    #[test]
    fn a_crash_gives_back_the_texts_it_held() {
        let entrusted = Mutex::new(VecDeque::from(["un", "deux", "trois"].map(String::from)));
        let told = std::cell::RefCell::new(Vec::new());
        let tell = |event| match event {
            PortalEvent::TypeFailed {
                text, untouched, ..
            } => told.borrow_mut().push((text, untouched)),
            _ => unreachable!(),
        };
        assert!(told_if_crashed(|| (), &entrusted, &tell).is_none());
        assert!(told.borrow().is_empty() && entrusted.locked().len() == 3);
        assert!(told_if_crashed(|| panic!("frappe"), &entrusted, &tell).is_some());
        let expected = [("un", false), ("deux", true), ("trois", true)];
        assert_eq!(*told.borrow(), expected.map(|(t, u)| (t.to_owned(), u)));
        assert!(entrusted.locked().is_empty());
    }

    /// Texte entendu à partir de `opened`, pendant `for_ms`.
    fn said(opened: Instant, for_ms: u64) -> Said {
        Said {
            opened,
            ended: opened + ms(for_ms),
        }
    }

    /// Rien n'est tapé raccourci tenu, ni juste après son relâchement.
    #[test]
    fn typing_waits_for_the_hands_to_leave_the_shortcut() {
        let start = Instant::now();
        let mut hands = Hands::FREE;
        let wait = |hands: &Hands, at| hands.before_typing(said(start, 0), at);
        assert_eq!(wait(&hands, start), None);
        hands.set(Some(start), true, start);
        assert!(wait(&hands, start).is_some());
        hands.set(None, true, start);
        assert_eq!(wait(&hands, start), Some(TYPE_GUARD));
        assert_eq!(wait(&hands, start + TYPE_GUARD), None);
        // Sans appui entre-temps, le relâchement ne se redit pas.
        hands.set(None, true, start + TYPE_GUARD);
        assert_eq!(hands.released_at, Some(start));
    }

    /// Répétition des touches coupée, relâchement perdu : le texte n'attend ni
    /// l'appui qui a ouvert le micro, ni longtemps celui qui l'a arrêté. Un
    /// appui plus récent, lui, tient peut-être encore Ctrl et Alt.
    #[test]
    fn a_lost_release_does_not_hold_the_text_back() {
        let t0 = Instant::now();
        let said = said(t0 + ms(50), 5010);
        let held = |since: u64, sees_release, at: u64| {
            let mut hands = Hands::FREE;
            hands.set(Some(t0 + ms(since)), sees_release, t0 + ms(since));
            hands.before_typing(said, t0 + ms(at)).is_some()
        };
        // Il a ouvert le micro.
        assert!(!held(0, false, 5100));
        // Touches répétées : encore tenue veut dire tenue.
        assert!(held(0, true, 5100));
        // Il l'a arrêté.
        assert!(held(5050, false, 6050));
        assert!(!held(5050, false, 7050));
        assert!(held(5050, true, 7050));
        // Un autre, après.
        assert!(held(5061, false, 60_000));
    }

    #[test]
    fn key_repeat_is_read_from_gsettings() {
        let read = "org.gnome.desktop.peripherals.keyboard delay uint32 800\n\
                    org.gnome.desktop.peripherals.keyboard numlock-state false\n\
                    org.gnome.desktop.peripherals.keyboard remember-numlock-state true\n\
                    org.gnome.desktop.peripherals.keyboard repeat false\n\
                    org.gnome.desktop.peripherals.keyboard repeat-interval uint32 100\n";
        let expected = KeyRepeat {
            enabled: false,
            delay: ms(800),
            interval: ms(100),
        };
        assert_eq!(KeyRepeat::parse(read), expected);
        assert_eq!(KeyRepeat::parse(""), KeyRepeat::default());
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Arrêt au second appui, Ctrl et Alt encore tenus : rien n'est tapé
    /// avant leur relâchement.
    #[test]
    fn typing_waits_for_the_keys_of_the_second_press() {
        let repeat = KeyRepeat::default();
        let t0 = Instant::now();
        let (mut hands, said) = (Hands::FREE, said(t0, 2010));
        let mut t = Trigger::new(MAX_HOLD);
        for (from, until) in [(0, 200), (2000, 2400)] {
            assert_eq!(t.activated(t0 + ms(from), &repeat), Some(Edge::Press));
            hands.set(t.pressed_at, true, t0 + ms(from));
            assert_eq!(hands.before_typing(said, t0 + ms(until - 1)), Some(TICK));
            assert_eq!(t.deactivated(), Some(Edge::Release));
            hands.set(t.pressed_at, true, t0 + ms(until));
            assert!(hands.before_typing(said, t0 + ms(until + 100)).is_some());
            assert_eq!(hands.before_typing(said, t0 + ms(until) + TYPE_GUARD), None);
        }
    }

    #[test]
    fn deactivated_releases() {
        let t0 = Instant::now();
        let mut t = Trigger::new(MAX_HOLD);
        assert_eq!(t.activated(t0, &KeyRepeat::default()), Some(Edge::Press));
        assert_eq!(t.activated(t0 + ms(530), &KeyRepeat::default()), None);
        assert_eq!(t.deactivated(), Some(Edge::Release));
        assert_eq!(t.deactivated(), None);
        assert!(t.pressed_at.is_none());
    }

    #[test]
    fn end_of_repeats_releases_when_deactivated_is_lost() {
        let repeat = KeyRepeat::default();
        let t0 = Instant::now();
        let mut t = Trigger::new(MAX_HOLD);
        t.activated(t0, &repeat);
        // Tenue : aucune fin avant la première répétition (500 ms).
        assert_eq!(t.tick(t0 + ms(400), &repeat), None);
        for k in 0..20 {
            t.activated(t0 + ms(500 + 30 * k), &repeat);
        }
        let last = t0 + ms(500 + 30 * 19);
        assert_eq!(t.tick(last + ms(100), &repeat), None);
        assert_eq!(t.tick(last + ms(120), &repeat), Some(Edge::Release));
        assert_eq!(t.tick(last + ms(200), &repeat), None);
    }

    #[test]
    fn short_tap_ends_after_the_repeat_delay() {
        let repeat = KeyRepeat::default();
        let t0 = Instant::now();
        let mut t = Trigger::new(MAX_HOLD);
        t.activated(t0, &repeat);
        assert_eq!(t.tick(t0 + ms(600), &repeat), None);
        assert_eq!(t.tick(t0 + ms(620), &repeat), Some(Edge::Release));
        // Nouvel appui ensuite.
        assert_eq!(t.activated(t0 + ms(900), &repeat), Some(Edge::Press));
    }

    #[test]
    fn without_key_repeat_only_deactivated_or_the_limit_ends() {
        let repeat = KeyRepeat {
            enabled: false,
            ..KeyRepeat::default()
        };
        let t0 = Instant::now();
        let mut t = Trigger::new(MAX_HOLD);
        t.activated(t0, &repeat);
        assert_eq!(t.tick(t0 + Duration::from_secs(60), &repeat), None);
        assert_eq!(t.tick(t0 + MAX_HOLD, &repeat), Some(Edge::Release));
        // `Deactivated` perdu : l'appui suivant arrête l'écoute.
        t.activated(t0, &repeat);
        assert_eq!(
            t.activated(t0 + Duration::from_secs(3), &repeat),
            Some(Edge::Release)
        );
        assert!(t.pressed_at.is_none());
    }

    /// Clavier qui note ses touches, et refuse celle de ce code.
    #[derive(Default)]
    struct Keys(std::cell::RefCell<Vec<(u32, bool)>>, Option<u32>);

    impl Keyboard for Keys {
        async fn key(&self, code: u32, pressed: bool) -> Result<(), String> {
            if self.1 == Some(code) {
                return Err("clavier parti".into());
            }
            self.0.borrow_mut().push((code, pressed));
            Ok(())
        }
    }

    /// Une touche refusée en route : ce qui est enfoncé est relâché, Verr. Maj
    /// revient d'après ce qui est parti, et l'échec dit s'il y a eu frappe.
    #[tokio::test]
    async fn a_key_refused_on_the_way_leaves_nothing_held() {
        let events = [(42, true), (30, true), (30, false), (42, false)];
        let caps = |sent: &[(u32, bool)]| vec![(58, true); sent.len()];
        let typed = async |refused| {
            let keys = Keys(Default::default(), Some(refused));
            let failed = send_keys(&keys, &events, caps, || None).await.unwrap_err();
            assert_eq!(failed.why, "clavier parti");
            (failed.untouched, keys.0.take())
        };
        let released = vec![(42, true), (42, false), (58, true)];
        assert_eq!(typed(30).await, (false, released));
        assert_eq!(typed(42).await, (true, Vec::new()));
    }

    /// Le jeton de frappe n'est lisible que par l'utilisateur, et remplace
    /// l'ancien en entier.
    #[test]
    fn the_typing_token_is_kept_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("voxbridge-jeton-{}", std::process::id()));
        let path = dir.join("voxbridge/jeton");
        for token in ["un-jeton-long", "court"] {
            save_token(&path, token).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), token);
        }
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Arrêtée au milieu d'une frappe : rien ne reste enfoncé.
    #[tokio::test]
    async fn stopping_mid_typing_releases_what_is_held() {
        let keys = Keys::default();
        // Maj, puis « A », relâchés dans l'ordre inverse.
        let events = [(42, true), (30, true), (30, false), (42, false)];
        let halt = || (keys.0.borrow().len() >= 2).then(|| "arrêt".to_owned());
        let done = send_keys(&keys, &events, |_| Vec::new(), halt).await;
        let stopped = |untouched| {
            Err(Failed {
                why: "arrêt".into(),
                untouched,
            })
        };
        assert_eq!(done, stopped(false));
        assert_eq!(*keys.0.borrow(), events);
        // Arrêtée avant la première touche : rien n'est écrit.
        let done = send_keys(&keys, &events, |_| Vec::new(), || Some("arrêt".into())).await;
        assert_eq!(done, stopped(true));
    }

    #[test]
    fn slow_repeat_settings_widen_the_gap() {
        let repeat = KeyRepeat {
            enabled: true,
            delay: ms(800),
            interval: ms(100),
        };
        assert_eq!(repeat.gap(), ms(400));
        assert_eq!(KeyRepeat::default().gap(), ms(120));
    }
}
