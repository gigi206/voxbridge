//! Téléchargement des poids Hibiki en arrière-plan, avec progression.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};

use voxbridge_core::config::HibikiWeights;

pub enum DownloadMsg {
    Progress { file: String, done: u64, total: u64 },
    Done(Result<(), String>),
}

/// Taille totale à télécharger (octets), si les poids sont épinglés.
pub fn download_size(weights: HibikiWeights) -> Option<u64> {
    #[cfg(feature = "hibiki")]
    {
        voxbridge_hibiki::weights::download_size(weights)
    }
    #[cfg(not(feature = "hibiki"))]
    {
        let _ = weights;
        None
    }
}

/// Place libérée en supprimant ces poids (fichiers partagés avec l'autre
/// variante exclus).
pub fn removable_size(weights: HibikiWeights) -> u64 {
    #[cfg(feature = "hibiki")]
    {
        voxbridge_hibiki::weights::removable_size(weights)
    }
    #[cfg(not(feature = "hibiki"))]
    {
        let _ = weights;
        0
    }
}

/// Supprime ces poids ; renvoie les octets libérés.
pub fn remove(weights: HibikiWeights) -> Result<u64, String> {
    #[cfg(feature = "hibiki")]
    {
        voxbridge_hibiki::weights::remove(weights)
    }
    #[cfg(not(feature = "hibiki"))]
    {
        let _ = weights;
        Err(without_hibiki())
    }
}

pub fn spawn(
    weights: HibikiWeights,
    tx: mpsc::Sender<DownloadMsg>,
    cancel: Arc<AtomicBool>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    std::thread::spawn(move || {
        let result = run(weights, &tx, &cancel, &*notify);
        let _ = tx.send(DownloadMsg::Done(result));
        notify();
    });
}

#[cfg(feature = "hibiki")]
fn run(
    weights: HibikiWeights,
    tx: &mpsc::Sender<DownloadMsg>,
    cancel: &AtomicBool,
    notify: &dyn Fn(),
) -> Result<(), String> {
    use std::time::{Duration, Instant};

    let mut last = Instant::now() - Duration::from_secs(1);
    voxbridge_hibiki::weights::download(
        weights,
        |p| {
            // Au plus 10 messages par seconde.
            if last.elapsed() >= Duration::from_millis(100) || p.done == p.total {
                last = Instant::now();
                let _ = tx.send(DownloadMsg::Progress {
                    file: p.file.clone(),
                    done: p.done,
                    total: p.total,
                });
                notify();
            }
        },
        cancel,
    )
    .map(|_| ())
}

#[cfg(not(feature = "hibiki"))]
fn run(
    _: HibikiWeights,
    _: &mpsc::Sender<DownloadMsg>,
    _: &AtomicBool,
    _: &dyn Fn(),
) -> Result<(), String> {
    Err(without_hibiki())
}

#[cfg(not(feature = "hibiki"))]
fn without_hibiki() -> String {
    crate::i18n::tr!(
        "voxbridge a été compilé sans Hibiki",
        "voxbridge was built without Hibiki",
        "此 voxbridge 版本未包含 Hibiki",
    )
    .to_owned()
}
