//! Téléchargement des poids Hibiki en arrière-plan, avec progression.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};

pub enum DownloadMsg {
    Progress { file: String, done: u64, total: u64 },
    Done(Result<(), String>),
}

/// Taille totale à télécharger (octets), si les poids sont épinglés.
pub fn download_size() -> Option<u64> {
    #[cfg(feature = "hibiki")]
    {
        voxbridge_hibiki::weights::download_size(Default::default())
    }
    #[cfg(not(feature = "hibiki"))]
    None
}

pub fn spawn(
    tx: mpsc::Sender<DownloadMsg>,
    cancel: Arc<AtomicBool>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    std::thread::spawn(move || {
        let result = run(&tx, &cancel, &*notify);
        let _ = tx.send(DownloadMsg::Done(result));
        notify();
    });
}

#[cfg(feature = "hibiki")]
fn run(
    tx: &mpsc::Sender<DownloadMsg>,
    cancel: &AtomicBool,
    notify: &dyn Fn(),
) -> Result<(), String> {
    use std::time::{Duration, Instant};

    let mut last = Instant::now() - Duration::from_secs(1);
    voxbridge_hibiki::weights::download(
        Default::default(),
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
fn run(_: &mpsc::Sender<DownloadMsg>, _: &AtomicBool, _: &dyn Fn()) -> Result<(), String> {
    Err("voxbridge a été compilé sans Hibiki".into())
}
