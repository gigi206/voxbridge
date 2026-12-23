//! Sortie du processus et onnxruntime. Ses destructeurs de sortie (registre
//! des schémas ONNX) font planter un fil encore dedans : vu sous gdb, SIGSEGV
//! dans `CreateSession` pendant `exit`, en fermant pendant le chargement de
//! Cohere. Chaque entrée dans onnxruntime passe par [`enter`] ; avant de
//! sortir, [`quiesce`] attend qu'il n'y en ait plus, et les autres fils qui
//! voudraient y entrer ensuite restent arrêtés jusqu'à la fin du processus.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::ThreadId;
use std::time::{Duration, Instant};
use voxbridge_core::sync::LockExt as _;

struct Gate {
    /// Fils dans onnxruntime.
    busy: AtomicUsize,
    closing: AtomicBool,
    /// Fils qui attendent la sortie : jamais arrêtés (ils la feraient attendre
    /// sans fin).
    closers: Mutex<Vec<ThreadId>>,
}

static GATE: Gate = Gate::new();

/// Passage dans onnxruntime, jusqu'à sa destruction.
pub(crate) struct Busy<'a>(&'a Gate);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gate {
    const fn new() -> Self {
        Self {
            busy: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
            closers: Mutex::new(Vec::new()),
        }
    }

    fn is_closer(&self) -> bool {
        let me = std::thread::current().id();
        self.closers.locked().contains(&me)
    }

    fn enter(&self) -> Busy<'_> {
        // Compté avant de regarder la sortie : `quiesce` voit l'un ou l'autre.
        self.busy.fetch_add(1, Ordering::SeqCst);
        if self.closing.load(Ordering::SeqCst) && !self.is_closer() {
            self.busy.fetch_sub(1, Ordering::SeqCst);
            loop {
                std::thread::park();
            }
        }
        Busy(self)
    }

    fn quiesce(&self, limit: Duration) -> bool {
        self.closers.locked().push(std::thread::current().id());
        self.closing.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + limit;
        while self.busy.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }
}

/// À prendre avant chaque appel à onnxruntime ou à transcribe.cpp (ggml a
/// aussi ses destructeurs de sortie) : chargement, calcul ; une
/// seule fois par fonction publique : un fil arrêté sur une entrée imbriquée
/// garderait la première comptée.
pub(crate) fn enter() -> Busy<'static> {
    GATE.enter()
}

/// Objet d'une bibliothèque native (modèle, session, flux) détruit sous la
/// garde : ses destructeurs ne courent jamais avec ceux de la sortie (si
/// elle a commencé, le fil se gare et rien n'est détruit). Jamais lâché sous
/// un autre [`enter`].
pub(crate) struct Gated<T>(Option<T>);

impl<T> Gated<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Some(value))
    }
}

impl<T> std::ops::Deref for Gated<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect("présent jusqu'à la destruction")
    }
}

impl<T> std::ops::DerefMut for Gated<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect("présent jusqu'à la destruction")
    }
}

impl<T> Drop for Gated<T> {
    fn drop(&mut self) {
        let _busy = enter();
        self.0 = None;
    }
}

/// Avant la sortie du processus : attend (au plus `limit`) qu'aucun fil ne
/// soit dans onnxruntime ; ceux qui voudraient y entrer ensuite restent
/// arrêtés. Faux si la limite est atteinte. Plusieurs fils peuvent l'appeler
/// (fenêtre, signal).
pub fn quiesce(limit: Duration) -> bool {
    GATE.quiesce(limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn exit_waits_for_threads_inside_onnxruntime() {
        let gate = Arc::new(Gate::new());
        let g = gate.clone();
        let loading = std::thread::spawn(move || {
            let _busy = g.enter();
            std::thread::sleep(Duration::from_millis(300));
        });
        std::thread::sleep(Duration::from_millis(50));
        let t = Instant::now();
        assert!(gate.quiesce(Duration::from_secs(5)));
        assert!(t.elapsed() >= Duration::from_millis(200));
        loading.join().unwrap();
    }

    #[test]
    fn exit_waits_no_longer_than_the_limit() {
        let gate = Gate::new();
        let busy = gate.enter();
        let t = Instant::now();
        // Le fil qui attend la sortie n'est pas arrêté, même en y entrant.
        assert!(!gate.quiesce(Duration::from_millis(100)));
        assert!(t.elapsed() < Duration::from_secs(2));
        drop(gate.enter());
        drop(busy);
        assert!(gate.quiesce(Duration::from_millis(100)));
    }

    #[test]
    fn no_thread_enters_onnxruntime_once_exit_has_begun() {
        let gate = Arc::new(Gate::new());
        assert!(gate.quiesce(Duration::from_millis(100)));
        let entered = Arc::new(AtomicBool::new(false));
        let (g, e) = (gate.clone(), entered.clone());
        // Arrêté pour de bon : jamais rejoint (fini avec le processus de test).
        std::thread::spawn(move || {
            let _busy = g.enter();
            e.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(!entered.load(Ordering::SeqCst));
        assert_eq!(gate.busy.load(Ordering::SeqCst), 0);
    }
}
