//! Fin de session (fermeture, extinction) : tant que quitter ferait perdre
//! quelque chose, le portail `Inhibit` fait demander à GNOME, qui nomme
//! voxbridge et dit pourquoi.

use std::time::{Duration, Instant};

use ashpd::desktop::inhibit::{InhibitFlags, InhibitOptions, InhibitProxy};
use futures_util::StreamExt as _;
use tokio::sync::oneshot;

use crate::dictation::portal::register_app;

/// Blocage refusé, ou perdu (portail redémarré) : redemandé au plus tôt après.
const RETRY: Duration = Duration::from_secs(30);

/// Le blocage tenu.
#[derive(Default)]
pub struct Hold(Option<Held>);

struct Held {
    reason: &'static str,
    asked: Instant,
    /// Le lâche en tombant ; fermé si la demande n'a pas tenu.
    release: oneshot::Sender<()>,
}

impl Hold {
    /// Bloque pour cette raison ; `None` : lâche. À rappeler tant qu'elle
    /// dure : une demande qui n'a pas tenu est refaite.
    pub fn set(&mut self, reason: Option<&'static str>) {
        self.set_with(reason, Instant::now(), inhibit);
    }

    fn set_with(
        &mut self,
        reason: Option<&'static str>,
        now: Instant,
        ask: impl FnOnce(&'static str) -> oneshot::Sender<()>,
    ) {
        let lost = |held: &Held| {
            held.release.is_closed() && now.saturating_duration_since(held.asked) >= RETRY
        };
        if self.0.as_ref().map(|held| held.reason) == reason && !self.0.as_ref().is_some_and(lost) {
            return;
        }
        self.0 = reason.map(|reason| Held {
            reason,
            asked: now,
            release: ask(reason),
        });
    }
}

/// Demande le blocage dans son fil ; il y tient jusqu'à ce que l'émetteur
/// rendu soit lâché.
fn inhibit(reason: &'static str) -> oneshot::Sender<()> {
    let (release, released) = oneshot::channel();
    std::thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
        else {
            return;
        };
        if let Err(e) = runtime.block_on(held(reason, released)) {
            eprintln!("voxbridge : fin de session non bloquée ({e})");
        }
    });
    release
}

async fn held(reason: &str, released: oneshot::Receiver<()>) -> ashpd::Result<()> {
    // Sans ce nom, GNOME nomme le programme comme il peut : pas une raison
    // de renoncer.
    let _ = register_app().await;
    let proxy = InhibitProxy::new().await?;
    let mut portal = proxy.receive_owner_changed().await?;
    let request = proxy
        .inhibit(
            None,
            InhibitFlags::Logout.into(),
            InhibitOptions::default().set_reason(reason),
        )
        .await?;
    tokio::select! {
        // Erreur : l'émetteur est tombé, c'est l'ordre de lâcher.
        _ = released => request.close().await,
        // Le portail s'arrête ou redémarre : le blocage est parti avec lui.
        _ = portal.next() => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une demande refusée, ou perdue avec le portail, est refaite sans hâte ;
    /// une demande qui tient ne l'est pas.
    #[test]
    fn a_lost_hold_is_asked_again() {
        let start = Instant::now();
        let mut hold = Hold::default();
        let mut asked = Vec::new();
        let mut set = |reason, at, keep: bool| {
            let mut kept = None;
            hold.set_with(reason, start + Duration::from_secs(at), |reason| {
                let (release, released) = oneshot::channel();
                kept = keep.then_some(released);
                asked.push((reason, at));
                release
            });
            kept
        };
        // Refusée : le fil finit, son côté tombe.
        set(Some("séance"), 0, false);
        set(Some("séance"), 1, true);
        let _held = set(Some("séance"), 30, true);
        set(Some("séance"), 90, true);
        // Une autre raison n'attend pas, et rien à bloquer ne demande rien.
        set(Some("workflow"), 91, false);
        set(None, 92, false);
        set(None, 200, false);
        assert_eq!(asked, [("séance", 0), ("séance", 30), ("workflow", 91)]);
    }

    fn logout_inhibited() -> bool {
        let out = std::process::Command::new("gdbus")
            .args(["call", "--session", "--dest", "org.gnome.SessionManager"])
            .args(["--object-path", "/org/gnome/SessionManager"])
            .args(["--method", "org.gnome.SessionManager.IsInhibited", "1"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains("true")
    }

    /// Dans une session GNOME, sans rien d'autre qui la bloque : le blocage
    /// apparaît, puis disparaît une fois lâché. Ne fait rien fermer.
    /// `cargo test -p voxbridge-app -- --ignored logout`
    #[test]
    #[ignore = "session GNOME requise"]
    fn a_held_logout_shows_then_goes_away() {
        let wait = || std::thread::sleep(std::time::Duration::from_secs(2));
        assert!(!logout_inhibited(), "un autre programme bloque déjà");
        let mut hold = Hold::default();
        hold.set(Some("essai de voxbridge"));
        wait();
        assert!(logout_inhibited());
        hold.set(None);
        wait();
        assert!(!logout_inhibited());
    }
}
