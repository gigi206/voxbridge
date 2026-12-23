//! Travail ponctuel lancé dans son fil : son résultat se lit quand il est là,
//! et la fenêtre est alors réveillée.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use eframe::egui;

use crate::i18n::tr;

pub(super) struct Job<T>(Arc<Mutex<Option<T>>>);

/// Résultat d'un travail dont le fil a paniqué.
pub(super) trait Crashed {
    fn crashed() -> Self;
}

impl<X> Crashed for Result<X, String> {
    fn crashed() -> Self {
        Err(stopped_unexpectedly().to_owned())
    }
}

/// Ce que dit un travail mort sans résultat.
pub(super) fn stopped_unexpectedly() -> &'static str {
    tr!("job.stopped_unexpectedly")
}

/// `work`, ou `crashed` s'il panique : sans résultat, la tâche resterait « en
/// cours » sans fin.
pub(super) fn guarded<T>(crashed: impl FnOnce() -> T, work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| crashed())
}

impl<T: Send + 'static> Job<T> {
    pub(super) fn spawn(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Self
    where
        T: Crashed,
    {
        Self::spawn_or(ctx, T::crashed, work)
    }

    /// Comme [`Self::spawn`] ; `crashed` : le résultat si `work` panique.
    pub(super) fn spawn_or(
        ctx: &egui::Context,
        crashed: impl FnOnce() -> T + Send + 'static,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Self {
        let slot = Arc::new(Mutex::new(None));
        let (out, ctx) = (slot.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = guarded(crashed, work);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_panics_ends_with_an_error() {
        let ctx = egui::Context::default();
        let job: Job<Result<(), String>> = Job::spawn(&ctx, || panic!("essai"));
        let t = std::time::Instant::now();
        while job.running() && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(job.result(), Some(Err(stopped_unexpectedly().to_owned())));
    }
}
