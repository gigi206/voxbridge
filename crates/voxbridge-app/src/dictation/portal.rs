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

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ashpd::desktop::PersistMode;
use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use ashpd::desktop::remote_desktop::{DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use ashpd::enumflags2::BitFlags;
use futures_util::{Stream, StreamExt};
use tokio::sync::mpsc as tmpsc;

use super::keymap::Keymap;
use super::launcher;
use crate::i18n::tr;

/// Identifiant de l'appli déjà déclaré aux portails par ce processus.
static REGISTERED: AtomicBool = AtomicBool::new(false);
/// Identifiant du raccourci (celui de l'essai du spike, déjà connu de GNOME).
const SHORTCUT_ID: &str = "dictee-espace";
fn typing_error(e: &ashpd::Error) -> String {
    tr!(
        format!("frappe : {e}"),
        format!("typing: {e}"),
        format!("输入：{e}"),
    )
}

fn shortcut_description() -> &'static str {
    tr!(
        "Dictée voxbridge (maintenir pour parler)",
        "voxbridge dictation (hold to talk)",
        "voxbridge 听写（按住说话）",
    )
}
/// Ctrl+Alt+D est pris par « afficher le bureau » d'Ubuntu (spike S-h §7).
const PREFERRED_TRIGGER: &str = "CTRL+ALT+space";
/// Raccourci de l'assistant : un appui montre ce que je peux répondre.
const ASSISTANT_ID: &str = "assistant";
fn assistant_description() -> &'static str {
    tr!(
        "Assistant voxbridge (ce que je peux répondre)",
        "voxbridge assistant (what I could answer)",
        "voxbridge 助手（我可以怎么回答）",
    )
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
            std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.peripherals.keyboard", key])
                .output()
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
/// `Deactivated`, se termine à ce délai.
#[derive(Debug, Default)]
pub struct Trigger {
    pressed_at: Option<Instant>,
    last: Option<Instant>,
    repeats: bool,
}

impl Trigger {
    pub fn activated(&mut self, now: Instant) -> Option<Edge> {
        self.last = Some(now);
        if self.pressed_at.is_some() {
            self.repeats = true;
            None
        } else {
            self.pressed_at = Some(now);
            self.repeats = false;
            Some(Edge::Press)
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
    /// Appui sur le raccourci de l'assistant.
    AssistantPressed,
    /// Texte tapé ; `missing` : caractères absents de la disposition.
    Typed {
        keys: usize,
        missing: Vec<char>,
        took: Duration,
    },
    TypeFailed(String),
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

type Signals<T> = Pin<Box<dyn Stream<Item = T>>>;

async fn next<T>(stream: &mut Option<Signals<T>>) -> Option<T> {
    match stream {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

async fn run(shortcut: bool, mut rx: tmpsc::UnboundedReceiver<Cmd>, send: &dyn Fn(PortalEvent)) {
    // L'identifiant doit être déclaré avant tout autre appel aux portails,
    // et seulement si son lanceur existe (sinon « App info not found »). Une
    // seule fois par processus : ashpd garde une connexion D-Bus pour tout le
    // processus, et le portail refuse une seconde déclaration (« Connection
    // already associated with an application ID », vu le 2026-10-16 après
    // un redémarrage du service).
    if launcher::installed()
        && !REGISTERED.swap(true, Ordering::Relaxed)
        && let Ok(id) = launcher::APP_ID.try_into()
        && let Err(e) = ashpd::register_host_app(id).await
        && !e.to_string().contains("already associated")
    {
        send(PortalEvent::Notice(tr!(
            format!("enregistrement de l'appli : {e}"),
            format!("registering the app: {e}"),
            format!("注册应用：{e}"),
        )));
    }
    let (mut activated, mut deactivated, mut changed, _session) = if shortcut {
        match bind_shortcuts().await {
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
    let mut released_at: Option<Instant> = None;
    let edge = |e: Option<Edge>, released_at: &mut Option<Instant>| match e {
        Some(Edge::Press) => send(PortalEvent::Pressed),
        Some(Edge::Release) => {
            *released_at = Some(Instant::now());
            send(PortalEvent::Released);
        }
        None => {}
    };
    loop {
        let pressed = trigger.is_pressed() || assistant.is_pressed();
        tokio::select! {
            cmd = rx.recv() => match cmd {
                Some(Cmd::Authorize) => {
                    send(PortalEvent::Authorization(authorize().await));
                }
                Some(Cmd::Type(text)) => {
                    let guard = released_at.map(|t| t + TYPE_GUARD);
                    let t = Instant::now();
                    match type_text(&text, guard).await {
                        Ok((keys, missing)) => send(PortalEvent::Typed {
                            keys,
                            missing,
                            took: t.elapsed(),
                        }),
                        Err(e) => send(PortalEvent::TypeFailed(e)),
                    }
                }
                Some(Cmd::Quit) | None => break,
            },
            Some(a) = next(&mut activated) => {
                if a == SHORTCUT_ID {
                    edge(trigger.activated(Instant::now()), &mut released_at);
                } else if a == ASSISTANT_ID
                    && assistant.activated(Instant::now()) == Some(Edge::Press)
                {
                    send(PortalEvent::AssistantPressed);
                }
            }
            Some(d) = next(&mut deactivated) => {
                if d == SHORTCUT_ID {
                    edge(trigger.deactivated(), &mut released_at);
                } else if d == ASSISTANT_ID {
                    assistant.deactivated();
                }
            }
            Some(t) = next(&mut changed) => send(PortalEvent::ShortcutsChanged(t)),
            () = tokio::time::sleep(TICK), if pressed => {
                let now = Instant::now();
                edge(trigger.tick(now, &repeat), &mut released_at);
                assistant.tick(now, &repeat);
            }
        }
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
        return Err(tr!(
            "lanceur absent : voxbridge n'est pas dans le menu des applications",
            "no launcher: voxbridge isn't in the applications menu",
            "没有启动器：voxbridge 不在应用程序菜单中",
        )
        .into());
    }
    if !launcher::in_app_scope() {
        return Err(
            "voxbridge n'a pas été ouvert depuis le menu des applications : le raccourci n'y \
             serait pas transmis"
                .into(),
        );
    }
    let e = |e: ashpd::Error| {
        tr!(
            format!("raccourci global : {e}"),
            format!("global shortcut: {e}"),
            format!("全局快捷键：{e}"),
        )
    };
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
        return Err(tr!("raccourcis refusés", "shortcuts refused", "快捷键被拒绝").into());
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
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("voxbridge/remote-desktop.token"))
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
async fn open_keyboard() -> Result<KeyboardSession, String> {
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
        Ok(request) => request.response().map_err(|err| {
            tr!(
                format!("frappe non autorisée ({err})"),
                format!("typing not allowed ({err})"),
                format!("不允许输入（{err}）"),
            )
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
    if let (Some(path), Some(new)) = (&token_file, started.restore_token()) {
        let _ = save_token(path, new);
    }
    if !started.devices().contains(DeviceType::Keyboard) {
        let _ = session.close().await;
        return Err(tr!(
            "clavier non autorisé pour la frappe",
            "keyboard not allowed for typing",
            "不允许使用键盘输入",
        )
        .into());
    }
    Ok((proxy, session, opened.elapsed()))
}

/// Autorisation donnée à l'avance (bouton de l'onglet) : rien n'est tapé.
async fn authorize() -> Result<(), String> {
    let (_proxy, session, _) = open_keyboard().await?;
    let _ = session.close().await;
    Ok(())
}

/// Session RemoteDesktop le temps de taper (l'icône de GNOME n'est affichée
/// que pendant ce temps), fermée ensuite.
async fn type_text(text: &str, guard: Option<Instant>) -> Result<(usize, Vec<char>), String> {
    let keymap = Keymap::load()?;
    let (events, missing) = keymap.events(text);
    if events.is_empty() {
        return Ok((0, missing));
    }
    let e = |e: ashpd::Error| typing_error(&e);
    let (proxy, session, took) = open_keyboard().await?;
    if took >= DIALOG_SUSPECTED {
        let _ = session.close().await;
        return Err(
            "frappe autorisée, mais rien n'a été tapé : la fenêtre d'autorisation avait le \
             clavier. Dicter de nouveau (le texte reste affiché dans la page Dictée)."
                .into(),
        );
    }
    if let Some(until) = guard {
        tokio::time::sleep_until(until.into()).await;
    }
    let mut down: Vec<u32> = Vec::new();
    let mut result = Ok(());
    for &(code, pressed) in &events {
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        if let Err(err) = proxy
            .notify_keyboard_keycode(&session, code as i32, state, Default::default())
            .await
        {
            result = Err(e(err));
            break;
        }
        if pressed {
            down.push(code);
        } else {
            down.retain(|&c| c != code);
            tokio::time::sleep(KEY_GAP).await;
        }
    }
    // Rien ne doit rester enfoncé (AltGr, Maj) après une erreur.
    for code in down.into_iter().rev() {
        let _ = proxy
            .notify_keyboard_keycode(
                &session,
                code as i32,
                KeyState::Released,
                Default::default(),
            )
            .await;
    }
    let _ = session.close().await;
    result.map(|()| (events.len(), missing))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn deactivated_releases() {
        let t0 = Instant::now();
        let mut t = Trigger::default();
        assert_eq!(t.activated(t0), Some(Edge::Press));
        assert_eq!(t.activated(t0 + ms(530)), None);
        assert_eq!(t.deactivated(), Some(Edge::Release));
        assert_eq!(t.deactivated(), None);
        assert!(!t.is_pressed());
    }

    #[test]
    fn end_of_repeats_releases_when_deactivated_is_lost() {
        let repeat = KeyRepeat::default();
        let t0 = Instant::now();
        let mut t = Trigger::default();
        t.activated(t0);
        // Tenue : aucune fin avant la première répétition (500 ms).
        assert_eq!(t.tick(t0 + ms(400), &repeat), None);
        for k in 0..20 {
            t.activated(t0 + ms(500 + 30 * k));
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
        t.activated(t0);
        assert_eq!(t.tick(t0 + ms(600), &repeat), None);
        assert_eq!(t.tick(t0 + ms(620), &repeat), Some(Edge::Release));
        // Nouvel appui ensuite.
        assert_eq!(t.activated(t0 + ms(900)), Some(Edge::Press));
    }

    #[test]
    fn without_key_repeat_only_deactivated_or_the_limit_ends() {
        let repeat = KeyRepeat {
            enabled: false,
            ..KeyRepeat::default()
        };
        let t0 = Instant::now();
        let mut t = Trigger::default();
        t.activated(t0);
        assert_eq!(t.tick(t0 + Duration::from_secs(60), &repeat), None);
        assert_eq!(t.tick(t0 + MAX_HOLD, &repeat), Some(Edge::Release));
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
