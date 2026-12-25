//! Raccourcis globaux de l'interface : une seule session du portail pour la
//! dictée (Ctrl+Alt+Espace par défaut) et l'assistant (Ctrl+Alt+A), déclarés
//! ensemble (voir `dictation::portal`). Ouverte tant que la dictée est
//! activée ou l'assistant démarré ; ses touches sont alors prises même pour
//! celle des deux fonctions qui ne tourne pas (l'appui est ignoré).
//!
//! Un fil reçoit les appuis et les donne directement au service visé, sans
//! passer par la fenêtre (cachée, elle n'est plus redessinée). Touches à
//! changer dans les Paramètres de GNOME : Applications → voxbridge →
//! Raccourcis globaux ; le changement arrive ici (`ShortcutsChanged`).

use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use voxbridge_core::sync::LockExt as _;

use crate::dictation::join_within;
use crate::dictation::portal::{Portal, PortalEvent, Triggers};
use crate::dictation::service::ShortcutSink;

/// Attente maximale de l'arrêt du fil des appuis.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// Où vont les appuis.
#[derive(Default)]
struct Targets {
    dictation: Option<ShortcutSink>,
    assistant: Option<mpsc::Sender<()>>,
}

/// Ce que les pages affichent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShortcutState {
    /// Touches des raccourcis déclarés.
    pub triggers: Option<Triggers>,
    /// Raccourcis indisponibles, et pourquoi.
    pub error: Option<String>,
    pub notice: Option<String>,
}

pub struct Shortcuts {
    portal: Option<Portal>,
    join: Option<JoinHandle<()>>,
    targets: Arc<Mutex<Targets>>,
    state: Arc<Mutex<ShortcutState>>,
}

impl Shortcuts {
    /// Déclare les raccourcis ; `notify` à chaque changement de l'état.
    pub fn spawn(notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::channel();
        let portal = Portal::spawn(true, tx, Arc::new(|| {}));
        let targets = Arc::new(Mutex::new(Targets::default()));
        let state = Arc::new(Mutex::new(ShortcutState::default()));
        let (t, s) = (targets.clone(), state.clone());
        let join = std::thread::Builder::new()
            .name("raccourcis".into())
            .spawn(move || dispatch(&rx, &t, &s, &*notify))
            .expect("création du thread des raccourcis");
        Self {
            portal: Some(portal),
            join: Some(join),
            targets,
            state,
        }
    }

    /// Services qui reçoivent les appuis (absent : appui ignoré).
    pub fn set_targets(
        &self,
        dictation: Option<ShortcutSink>,
        assistant: Option<mpsc::Sender<()>>,
    ) {
        let mut t = self.targets.locked();
        t.dictation = dictation;
        t.assistant = assistant;
    }

    pub fn state(&self) -> ShortcutState {
        self.state.locked().clone()
    }
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        // Portail fermé : son fil s'arrête, puis celui des appuis (entrée finie).
        drop(self.portal.take());
        // GNOME peut tarder à répondre au portail : pas d'attente sans fin.
        if let Some(join) = self.join.take() {
            join_within(join, STOP_WAIT);
        }
    }
}

fn dispatch(
    rx: &mpsc::Receiver<PortalEvent>,
    targets: &Mutex<Targets>,
    state: &Mutex<ShortcutState>,
    notify: &dyn Fn(),
) {
    for event in rx {
        match event {
            PortalEvent::Pressed => {
                if let Some(d) = &targets.locked().dictation {
                    d.press();
                }
            }
            PortalEvent::Released => {
                if let Some(d) = &targets.locked().dictation {
                    d.release();
                }
            }
            PortalEvent::PressedAgain => {
                if let Some(d) = &targets.locked().dictation {
                    d.press_again();
                }
            }
            PortalEvent::AssistantPressed => {
                if let Some(a) = &targets.locked().assistant {
                    let _ = a.send(());
                }
            }
            PortalEvent::ShortcutsReady(t) | PortalEvent::ShortcutsChanged(t) => {
                let mut s = state.locked();
                s.triggers = Some(t);
                s.error = None;
                drop(s);
                notify();
            }
            PortalEvent::ShortcutUnavailable(e) => {
                let mut s = state.locked();
                s.triggers = None;
                s.error = Some(e);
                drop(s);
                notify();
            }
            PortalEvent::Notice(n) => {
                state.locked().notice = Some(n);
                notify();
            }
            // Frappe : pas par cette session.
            PortalEvent::Typed { .. }
            | PortalEvent::TypeFailed { .. }
            | PortalEvent::Authorization(_) => {}
        }
    }
}
