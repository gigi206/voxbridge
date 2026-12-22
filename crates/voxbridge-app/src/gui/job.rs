//! Travail ponctuel lancé dans son fil : son résultat se lit quand il est là,
//! et la fenêtre est alors réveillée.

use std::sync::{Arc, Mutex};

use eframe::egui;

pub(super) struct Job<T>(Arc<Mutex<Option<T>>>);

impl<T: Send + 'static> Job<T> {
    pub(super) fn spawn(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Self {
        let slot = Arc::new(Mutex::new(None));
        let (out, ctx) = (slot.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = work();
            if let Ok(mut s) = out.lock() {
                *s = Some(result);
            }
            super::wake(&ctx);
        });
        Self(slot)
    }
}

impl<T> Job<T> {
    pub(super) fn running(&self) -> bool {
        self.0.lock().is_ok_and(|s| s.is_none())
    }

    /// Résultat, laissé en place ; `None` tant que la tâche tourne.
    pub(super) fn result(&self) -> Option<T>
    where
        T: Clone,
    {
        self.0.lock().ok()?.clone()
    }

    /// Résultat pris : la tâche est alors à jeter.
    pub(super) fn take(&self) -> Option<T> {
        self.0.lock().ok()?.take()
    }

    /// Lit ou complète le résultat sur place, s'il est là.
    pub(super) fn with_result<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        self.0.lock().ok()?.as_mut().map(f)
    }

    /// Tâche déjà finie (ou qui ne finira pas), pour les essais.
    #[cfg(test)]
    pub(super) fn done(result: Option<T>) -> Self {
        Self(Arc::new(Mutex::new(result)))
    }
}
