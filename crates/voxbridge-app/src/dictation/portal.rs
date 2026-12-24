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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ashpd::desktop::PersistMode;
use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use ashpd::desktop::remote_desktop::{DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use ashpd::enumflags2::BitFlags;
use futures_util::{Stream, StreamExt};
use tokio::sync::mpsc as tmpsc;
use voxbridge_core::sync::LockExt as _;

use super::keymap::{Keymap, mostly_missing};
use super::launcher;
use crate::i18n::tr;
use crate::process::output_within;

/// Identifiant de l'appli déjà déclaré aux portails par ce processus.
static REGISTERED: AtomicBool = AtomicBool::new(false);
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
/// Appui le plus long sans répétition ni relâchement reçu.
const MAX_HOLD: Duration = Duration::from_secs(300);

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
    /// Réglages de GNOME (`org.gnome.desktop.peripherals.keyboard`), sinon
    /// ceux par défaut (500 ms, puis toutes les 30 ms).
    pub fn from_gnome() -> Self {
        let get = |key: &str| {
            let mut gsettings = std::process::Command::new("gsettings");
            gsettings.args(["get", "org.gnome.desktop.peripherals.keyboard", key]);
            output_within(&mut gsettings, GSETTINGS_LIMIT)
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        };
        let ms = |v: Option<String>, default: Duration| {
            v.and_then(|v| v.rsplit(' ').next()?.parse::<u64>().ok())
                .map_or(default, Duration::from_millis)
        };
        let base = Self::default();
        Self {
            enabled: get("repeat").is_none_or(|v| v != "false"),
            delay: ms(get("delay"), base.delay),
            interval: ms(get("repeat-interval"), base.interval),
        }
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
#[derive(Debug, Default)]
pub struct Trigger {
    pressed_at: Option<Instant>,
    last: Option<Instant>,
    repeats: bool,
}

impl Trigger {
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
            now.duration_since(pressed_at) >= MAX_HOLD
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

    pub fn is_pressed(&self) -> bool {
        self.pressed_at.is_some()
    }
}

/// Touches des raccourcis, décrites par GNOME (« Ctrl+Alt+Espace ») ;
/// `None` : raccourci refusé.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Triggers {
    pub dictation: Option<String>,
    pub assistant: Option<String>,
}

impl Triggers {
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
    Type(String),
    Authorize,
    Quit,
}

/// Portails dans leur propre thread (runtime tokio, une seule connexion D-Bus
/// enregistrée sous l'identifiant de l'appli).
pub struct Portal {
    tx: tmpsc::UnboundedSender<Cmd>,
    join: Option<JoinHandle<()>>,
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
        let join = std::thread::Builder::new()
            .name("portails".into())
            .spawn(move || {
                let send = move |event| {
                    let _ = events.send(event);
                    notify();
                };
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        send(PortalEvent::ShortcutUnavailable(e.to_string()));
                        return;
                    }
                };
                runtime.block_on(run(shortcut, rx, &send));
            })
            .expect("création du thread des portails");
        Self {
            tx,
            join: Some(join),
        }
    }

    /// Tape `text` dans la fenêtre active.
    pub fn type_text(&self, text: &str) {
        let _ = self.tx.send(Cmd::Type(text.to_owned()));
    }

    /// Demande l'autorisation de frappe (fenêtre de GNOME la première fois)
    /// sans rien taper.
    pub fn authorize(&self) {
        let _ = self.tx.send(Cmd::Authorize);
    }
}

/// Une autorisation de frappe a déjà été accordée (jeton enregistré).
pub fn authorized() -> bool {
    token_path().is_some_and(|p| p.is_file())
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
    held: bool,
    released_at: Option<Instant>,
}

impl Hands {
    fn set(&mut self, held: bool, now: Instant) {
        if self.held && !held {
            self.released_at = Some(now);
        }
        self.held = held;
    }

    /// Temps à laisser avant de commencer à taper.
    fn before_typing(&self, now: Instant) -> Option<Duration> {
        if self.held {
            return Some(TICK);
        }
        let until = self.released_at? + TYPE_GUARD;
        (now < until).then(|| until - now)
    }
}

static HANDS: Mutex<Hands> = Mutex::new(Hands {
    held: false,
    released_at: None,
});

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

type Signals<T> = Pin<Box<dyn Stream<Item = T>>>;

async fn next<T>(stream: &mut Option<Signals<T>>) -> Option<T> {
    match stream {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

/// Se fait connaître des portails sous le nom du lanceur. L'identifiant doit
/// être déclaré avant tout autre appel aux portails, et seulement si son
/// lanceur existe (sinon « App info not found »). Une seule fois par
/// processus : ashpd garde une connexion D-Bus pour tout le processus, et le
/// portail refuse une seconde déclaration (« Connection already associated
/// with an application ID », vu le 2026-10-16 après un redémarrage du
/// service).
pub(crate) async fn register_app() -> ashpd::Result<()> {
    if launcher::installed()
        && !REGISTERED.swap(true, Ordering::Relaxed)
        && let Ok(id) = launcher::APP_ID.try_into()
        && let Err(e) = ashpd::register_host_app(id).await
        && !e.to_string().contains("already associated")
    {
        return Err(e);
    }
    Ok(())
}

async fn run(shortcut: bool, mut rx: tmpsc::UnboundedReceiver<Cmd>, send: &dyn Fn(PortalEvent)) {
    if let Err(e) = register_app().await {
        send(PortalEvent::Notice(tr!(
            "dictation_portal.registering_the_app"
        )));
    }
    // Commandes arrivées pendant une attente.
    let mut later = VecDeque::new();
    let (mut activated, mut deactivated, mut changed, _session) = if shortcut {
        let Some(bound) = unless_quit(bind_shortcuts(), &mut rx, &mut later).await else {
            return;
        };
        match bound {
            Ok((triggers, activated, deactivated, changed, session)) => {
                send(PortalEvent::ShortcutsReady(triggers));
                (
                    Some(activated),
                    Some(deactivated),
                    Some(changed),
                    Some(session),
                )
            }
            Err(e) => {
                send(PortalEvent::ShortcutUnavailable(e));
                (None, None, None, None)
            }
        }
    } else {
        (None, None, None, None)
    };
    let repeat = KeyRepeat::from_gnome();
    let mut trigger = Trigger::default();
    // Raccourci de l'assistant : seul l'appui compte (répétitions ignorées).
    let mut assistant = Trigger::default();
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
            && let Some(text) = waiting.pop_front()
        {
            typing = Some(Box::pin(deliver(text, send, &state)));
        }
        let pressed = trigger.is_pressed() || assistant.is_pressed();
        if shortcut {
            HANDS.locked().set(pressed, Instant::now());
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
                Some(Cmd::Type(text)) => waiting.push_back(text),
                Some(Cmd::Quit) | None => break,
            },
            () = async { typing.as_mut().expect("frappe en cours").await }, if typing.is_some() => {
                typing = None;
            }
            Some(a) = next(&mut activated) => {
                let now = Instant::now();
                if a == SHORTCUT_ID {
                    match trigger.activated(now, &repeat) {
                        // Ce que ce nouvel appui veut dire dépend de la façon
                        // de dicter.
                        Some(Edge::Release) => send(PortalEvent::PressedAgain),
                        e => edge(e),
                    }
                } else if a == ASSISTANT_ID
                    // Répétition coupée : chaque `Activated` est un appui.
                    && (assistant.activated(now, &repeat) == Some(Edge::Press) || !repeat.enabled)
                {
                    send(PortalEvent::AssistantPressed);
                }
            }
            Some(d) = next(&mut deactivated) => {
                if d == SHORTCUT_ID {
                    edge(trigger.deactivated());
                } else if d == ASSISTANT_ID {
                    assistant.deactivated();
                }
            }
            Some(t) = next(&mut changed) => send(PortalEvent::ShortcutsChanged(t)),
            () = tokio::time::sleep(TICK), if pressed => {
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

type Bound = (
    Triggers,
    Signals<String>,
    Signals<String>,
    Signals<Triggers>,
    ashpd::desktop::Session<GlobalShortcuts>,
);

async fn bind_shortcuts() -> Result<Bound, String> {
    if !launcher::installed() {
        return Err(tr!("dictation_portal.no_launcher_voxbridge_isnt_in_the").into());
    }
    if !launcher::in_app_scope() {
        return Err(tr!("dictation_portal.opened_outside_the_menu").into());
    }
    let e = |e: ashpd::Error| tr!("dictation_portal.global_shortcut");
    let proxy = GlobalShortcuts::new().await.map_err(e)?;
    let session = proxy.create_session(Default::default()).await.map_err(e)?;
    // Toujours les deux (voir l'en-tête du module).
    let wanted = [
        NewShortcut::new(SHORTCUT_ID, shortcut_description()).preferred_trigger(PREFERRED_TRIGGER),
        NewShortcut::new(ASSISTANT_ID, assistant_description())
            .preferred_trigger(ASSISTANT_TRIGGER),
    ];
    let bound = proxy
        .bind_shortcuts(&session, &wanted, None, Default::default())
        .await
        .map_err(e)?
        .response()
        .map_err(e)?;
    let triggers = Triggers::of(bound.shortcuts());
    if triggers.dictation.is_none() && triggers.assistant.is_none() {
        return Err(tr!("dictation_portal.shortcuts_refused").into());
    }
    let activated = proxy
        .receive_activated()
        .await
        .map_err(e)?
        .map(|a| a.shortcut_id().to_owned());
    let deactivated = proxy
        .receive_deactivated()
        .await
        .map_err(e)?
        .map(|d| d.shortcut_id().to_owned());
    let changed = proxy
        .receive_shortcuts_changed()
        .await
        .map_err(e)?
        .map(|c| Triggers::of(c.shortcuts()));
    Ok((
        triggers,
        Box::pin(activated),
        Box::pin(deactivated),
        Box::pin(changed),
        session,
    ))
}

/// Jeton de l'autorisation de frappe (renouvelé à chaque session).
fn token_path() -> Option<PathBuf> {
    voxbridge_paths::state_file("remote-desktop.token")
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
    let token_file = token_path();
    let token = token_file
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok());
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
        Ok(request) => request
            .response()
            .map_err(|err| tr!("dictation_portal.typing_not_allowed")),
        Err(err) => Err(e(err)),
    };
    let started = match started {
        Ok(started) => started,
        Err(err) => {
            let _ = session.close().await;
            return Err(err);
        }
    };
    if let (Some(path), Some(new)) = (&token_file, started.restore_token())
        && let Err(e) = save_token(path, new)
    {
        // Sans lui, GNOME redemandera l'autorisation et rien ne sera tapé.
        send(PortalEvent::Notice(tr!(
            "dictation_portal.typing_permission_not_kept",
            e = voxbridge_core::i18n::io_reason(&e)
        )));
    }
    if !started.devices().contains(DeviceType::Keyboard) {
        let _ = session.close().await;
        return Err(tr!("dictation_portal.keyboard_not_allowed_for_typing").into());
    }
    Ok((proxy, session, opened.elapsed()))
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
async fn deliver(text: String, send: &dyn Fn(PortalEvent), state: &Typing) {
    let t = Instant::now();
    let done = type_text(&text, &send, state).await;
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
        return Err(Failed::from(
            tr!("dictation_portal.typing_allowed_but_nothing_typed").to_owned(),
        ));
    }
    while !state.stop.get() {
        let wait = HANDS.locked().before_typing(Instant::now());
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
        (state.stop.get() || HANDS.locked().held)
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
        let _ = tx.send(Cmd::Type("bonjour".into()));
        let _ = tx.send(Cmd::Quit);
        let never = std::future::pending::<()>();
        assert_eq!(unless_quit(never, &mut rx, &mut later).await, None);
        assert!(matches!(later.pop_front(), Some(Cmd::Type(t)) if t == "bonjour"));
        // Réponse arrivée : rendue, rien n'est perdu.
        assert_eq!(unless_quit(async { 7 }, &mut rx, &mut later).await, Some(7));
    }

    /// Rien n'est tapé raccourci tenu, ni juste après son relâchement.
    #[test]
    fn typing_waits_for_the_hands_to_leave_the_shortcut() {
        let start = Instant::now();
        let mut hands = Hands {
            held: false,
            released_at: None,
        };
        assert_eq!(hands.before_typing(start), None);
        hands.set(true, start);
        assert!(hands.before_typing(start).is_some());
        hands.set(false, start);
        assert_eq!(hands.before_typing(start), Some(TYPE_GUARD));
        assert_eq!(hands.before_typing(start + TYPE_GUARD), None);
        // Sans appui entre-temps, le relâchement ne se redit pas.
        hands.set(false, start + TYPE_GUARD);
        assert_eq!(hands.released_at, Some(start));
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
        let mut hands = Hands {
            held: false,
            released_at: None,
        };
        let mut t = Trigger::default();
        for (from, until) in [(0, 200), (2000, 2400)] {
            assert_eq!(t.activated(t0 + ms(from), &repeat), Some(Edge::Press));
            hands.set(t.is_pressed(), t0 + ms(from));
            assert_eq!(hands.before_typing(t0 + ms(until - 1)), Some(TICK));
            assert_eq!(t.deactivated(), Some(Edge::Release));
            hands.set(t.is_pressed(), t0 + ms(until));
            assert!(hands.before_typing(t0 + ms(until + 100)).is_some());
            assert_eq!(hands.before_typing(t0 + ms(until) + TYPE_GUARD), None);
        }
    }

    #[test]
    fn deactivated_releases() {
        let t0 = Instant::now();
        let mut t = Trigger::default();
        assert_eq!(t.activated(t0, &KeyRepeat::default()), Some(Edge::Press));
        assert_eq!(t.activated(t0 + ms(530), &KeyRepeat::default()), None);
        assert_eq!(t.deactivated(), Some(Edge::Release));
        assert_eq!(t.deactivated(), None);
        assert!(!t.is_pressed());
    }

    #[test]
    fn end_of_repeats_releases_when_deactivated_is_lost() {
        let repeat = KeyRepeat::default();
        let t0 = Instant::now();
        let mut t = Trigger::default();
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
        let mut t = Trigger::default();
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
        let mut t = Trigger::default();
        t.activated(t0, &repeat);
        assert_eq!(t.tick(t0 + Duration::from_secs(60), &repeat), None);
        assert_eq!(t.tick(t0 + MAX_HOLD, &repeat), Some(Edge::Release));
        // `Deactivated` perdu : l'appui suivant arrête l'écoute.
        t.activated(t0, &repeat);
        assert_eq!(
            t.activated(t0 + Duration::from_secs(3), &repeat),
            Some(Edge::Release)
        );
        assert!(!t.is_pressed());
    }

    /// Arrêtée au milieu d'une frappe : rien ne reste enfoncé.
    #[tokio::test]
    async fn stopping_mid_typing_releases_what_is_held() {
        #[derive(Default)]
        struct Keys(std::cell::RefCell<Vec<(u32, bool)>>);
        impl Keyboard for Keys {
            async fn key(&self, code: u32, pressed: bool) -> Result<(), String> {
                self.0.borrow_mut().push((code, pressed));
                Ok(())
            }
        }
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
