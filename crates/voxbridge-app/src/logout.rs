//! Fin de session (fermeture, extinction) : tant que quitter ferait perdre
//! quelque chose, le portail `Inhibit` fait demander à GNOME, qui nomme
//! voxbridge et dit pourquoi.

use ashpd::desktop::inhibit::{InhibitFlags, InhibitOptions, InhibitProxy};
use tokio::sync::oneshot;

use crate::dictation::portal::register_app;

/// Le blocage tenu : sa raison, et l'émetteur qui le lâche en tombant.
#[derive(Default)]
pub struct Hold(Option<(&'static str, oneshot::Sender<()>)>);

impl Hold {
    /// Bloque pour cette raison ; `None` : lâche.
    pub fn set(&mut self, reason: Option<&'static str>) {
        if self.0.as_ref().map(|(held, _)| *held) != reason {
            self.0 = reason.map(|reason| (reason, inhibit(reason)));
        }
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
    let request = InhibitProxy::new()
        .await?
        .inhibit(
            None,
            InhibitFlags::Logout.into(),
            InhibitOptions::default().set_reason(reason),
        )
        .await?;
    // Erreur : l'émetteur est tombé, c'est l'ordre de lâcher.
    let _ = released.await;
    request.close().await
}

#[cfg(test)]
mod tests {
    use super::*;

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
