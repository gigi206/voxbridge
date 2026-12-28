//! Téléchargement des poids Hibiki en arrière-plan, avec progression.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};

use voxbridge_core::config::HibikiWeights;
use voxbridge_fetch::Place;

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

/// Octets qu'il faudrait écrire, fichiers déjà là déduits.
pub fn to_write(weights: HibikiWeights) -> Option<u64> {
    #[cfg(feature = "hibiki")]
    {
        voxbridge_hibiki::weights::to_write(weights)
    }
    #[cfg(not(feature = "hibiki"))]
    {
        let _ = weights;
        None
    }
}

/// Révision de leur dépôt ; aucune sans Hibiki dans le programme.
pub fn revision(weights: HibikiWeights) -> Option<&'static str> {
    #[cfg(feature = "hibiki")]
    {
        Some(voxbridge_hibiki::weights::revision(weights))
    }
    #[cfg(not(feature = "hibiki"))]
    {
        let _ = weights;
        None
    }
}

/// Dossiers de ces poids ; aucun sans Hibiki dans le programme.
pub fn place(weights: HibikiWeights) -> Option<Place> {
    #[cfg(feature = "hibiki")]
    {
        voxbridge_hibiki::weights::place(weights)
    }
    #[cfg(not(feature = "hibiki"))]
    {
        let _ = weights;
        None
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
    crate::i18n::tr!("weights_dl.voxbridge_was_built_without_hibiki").to_owned()
}
