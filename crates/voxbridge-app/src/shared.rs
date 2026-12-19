//! Ressource partagée à la demande : lancée par le premier qui la demande,
//! réutilisée tant qu'elle sert et vit, arrêtée quand le dernier la lâche
//! (son `Drop`).

use std::sync::{Arc, Mutex, Weak};

pub struct OnDemand<T>(Mutex<Weak<T>>);

impl<T> OnDemand<T> {
    pub const fn new() -> Self {
        Self(Mutex::new(Weak::new()))
    }

    /// La ressource en service si `alive` la dit vivante, sinon une nouvelle,
    /// de `launch` (un échec n'est pas gardé : le suivant réessaie).
    pub fn get<E>(
        &self,
        alive: impl Fn(&T) -> bool,
        launch: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        let mut current = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(running) = current.upgrade().filter(|t| alive(t)) {
            return Ok(running);
        }
        let launched = Arc::new(launch()?);
        *current = Arc::downgrade(&launched);
        Ok(launched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static LAUNCHED: AtomicUsize = AtomicUsize::new(0);
    static STOPPED: AtomicUsize = AtomicUsize::new(0);

    struct Server {
        dead: AtomicBool,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            STOPPED.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn launch() -> Result<Server, ()> {
        LAUNCHED.fetch_add(1, Ordering::Relaxed);
        Ok(Server {
            dead: AtomicBool::new(false),
        })
    }

    fn alive(s: &Server) -> bool {
        !s.dead.load(Ordering::Relaxed)
    }

    #[test]
    fn one_server_for_all_users_stopped_with_the_last() {
        let shared = OnDemand::new();
        let count = || {
            (
                LAUNCHED.load(Ordering::Relaxed),
                STOPPED.load(Ordering::Relaxed),
            )
        };
        let (first, second) = (shared.get(alive, launch), shared.get(alive, launch));
        assert_eq!(count(), (1, 0));
        drop(first);
        // Le premier parti, le second s'en sert encore.
        assert_eq!(count(), (1, 0));
        drop(second);
        assert_eq!(count(), (1, 1));
        // Plus personne : le suivant en relance un.
        let third = shared.get(alive, launch).unwrap();
        assert_eq!(count(), (2, 1));
        // Mort en service : le suivant en relance un, l'ancien vit tant
        // qu'il est tenu.
        third.dead.store(true, Ordering::Relaxed);
        let fourth = shared.get(alive, launch).unwrap();
        assert_eq!(count(), (3, 1));
        drop((third, fourth));
        assert_eq!(count(), (3, 3));
        // Un échec n'est pas gardé.
        assert!(shared.get(alive, || Err::<Server, ()>(())).is_err());
        drop(shared.get(alive, launch));
        assert_eq!(count(), (4, 4));
    }
}
