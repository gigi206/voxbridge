//! Ressource partagée à la demande : lancée par le premier qui la demande,
//! réutilisée tant qu'elle sert et vit, arrêtée quand le dernier la lâche
//! (son `Drop`). Une nouvelle ne part qu'une fois l'arrêt de la précédente
//! terminé : deux ne tiennent jamais la carte graphique ensemble.

use std::ops::Deref;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};

pub struct OnDemand<T>(Mutex<Slot<T>>);

struct Slot<T> {
    current: Weak<Held<T>>,
    /// Fin de l'arrêt de la ressource courante.
    gone: Option<Arc<Gone>>,
}

/// Ressource tenue (se lit comme `T`).
pub struct Held<T> {
    value: T,
    // Lâché après `value` : l'arrêt est fini.
    _gone: Signal,
}

impl<T> Deref for Held<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

#[derive(Default)]
struct Gone {
    done: Mutex<bool>,
    changed: Condvar,
}

struct Signal(Arc<Gone>);

impl Drop for Signal {
    fn drop(&mut self) {
        *lock(&self.0.done) = true;
        self.0.changed.notify_all();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl<T> OnDemand<T> {
    pub const fn new() -> Self {
        Self(Mutex::new(Slot {
            current: Weak::new(),
            gone: None,
        }))
    }

    /// La ressource en service si `alive` la dit vivante, sinon une nouvelle,
    /// de `launch` (un échec n'est pas gardé : le suivant réessaie). Lâchée
    /// à l'instant par son dernier utilisateur, elle finit de s'arrêter
    /// avant ; morte en service, elle vit tant qu'elle est tenue.
    pub fn get<E>(
        &self,
        alive: impl Fn(&T) -> bool,
        launch: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<Held<T>>, E> {
        let mut slot = lock(&self.0);
        match slot.current.upgrade() {
            Some(running) if alive(&running) => return Ok(running),
            Some(_dead) => {}
            None => {
                if let Some(gone) = &slot.gone {
                    let mut done = lock(&gone.done);
                    while !*done {
                        done = gone.changed.wait(done).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        }
        let gone = Arc::new(Gone::default());
        let launched = Arc::new(Held {
            value: launch()?,
            _gone: Signal(gone.clone()),
        });
        slot.current = Arc::downgrade(&launched);
        slot.gone = Some(gone);
        Ok(launched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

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

    /// Serveur long à s'arrêter.
    struct Slow;

    static STOPPING: AtomicBool = AtomicBool::new(false);

    impl Drop for Slow {
        fn drop(&mut self) {
            STOPPING.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
            STOPPING.store(false, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_new_server_waits_for_the_previous_one_to_stop() {
        let shared: Arc<OnDemand<Slow>> = Arc::new(OnDemand::new());
        let first = shared.get(|_| true, || Ok::<_, ()>(Slow)).unwrap();
        let last_user = std::thread::spawn(move || drop(first));
        while !STOPPING.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        let second = shared.get(
            |_| true,
            || {
                assert!(!STOPPING.load(Ordering::SeqCst), "lancé pendant l'arrêt");
                Ok::<_, ()>(Slow)
            },
        );
        assert!(second.is_ok());
        last_user.join().unwrap();
    }
}
