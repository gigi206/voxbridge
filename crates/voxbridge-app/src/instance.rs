//! Une seule fenêtre de voxbridge par configuration. La croix cache la
//! fenêtre (absente alors du dock) : un nouveau lancement (menu, dock,
//! terminal) réaffiche celle qui tourne déjà puis s'arrête, au lieu d'ouvrir
//! un second voxbridge (seconde icône, raccourci de dictée en double).
//!
//! Un verrou et un socket dans `$XDG_RUNTIME_DIR`, que l'utilisateur seul peut
//! ouvrir : un autre compte ne peut ni appeler la fenêtre ni prendre la place.
//! Le noyau lâche le verrou à la fin du processus, même après un plantage ; le
//! socket resté là est alors remplacé. Leur nom dépend du dossier de
//! configuration (une configuration d'essai a sa propre fenêtre).

use std::fs::{self, File, TryLockError};
use std::io::{self, Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::settings;

/// Demande envoyée par un nouveau lancement.
const SHOW: &[u8] = b"afficher\n";

pub enum Claim {
    /// Premier lancement : écouter les suivants avec [`serve`].
    First(Listening),
    /// Un voxbridge tournait déjà : sa fenêtre est réaffichée.
    AlreadyRunning,
    /// Vérification impossible : on continue sans.
    Unchecked(String),
}

/// La place prise : le socket qui écoute, et le verrou gardé tant qu'il écoute.
pub struct Listening {
    listener: UnixListener,
    socket: PathBuf,
    _lock: File,
}

/// FNV-1a 64 bits : nom court et stable pour un chemin.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn name() -> String {
    let config = settings::config_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("voxbridge-fenetre-{:016x}", fnv1a(config.as_bytes()))
}

pub fn claim() -> Claim {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => claim_in(&dir, &name()),
        _ => Claim::Unchecked("XDG_RUNTIME_DIR absent".into()),
    }
}

fn claim_in(dir: &Path, name: &str) -> Claim {
    let socket = dir.join(format!("{name}.sock"));
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{name}.lock")));
    let lock = match lock {
        Ok(lock) => lock,
        Err(e) => return Claim::Unchecked(e.to_string()),
    };
    match lock.try_lock() {
        // Le verrou est à nous : un socket resté là ne répond plus à personne.
        Ok(()) => match remove(&socket).and_then(|()| UnixListener::bind(&socket)) {
            Ok(listener) => Claim::First(Listening {
                listener,
                socket,
                _lock: lock,
            }),
            Err(e) => Claim::Unchecked(e.to_string()),
        },
        Err(TryLockError::WouldBlock) => match show_the_other(&socket) {
            Ok(()) => Claim::AlreadyRunning,
            Err(e) => Claim::Unchecked(format!("voxbridge déjà ouvert injoignable : {e}")),
        },
        Err(TryLockError::Error(e)) => Claim::Unchecked(e.to_string()),
    }
}

fn remove(socket: &Path) -> io::Result<()> {
    match fs::remove_file(socket) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Deux lancements au même instant : le premier a le verrou un peu avant
/// d'écouter.
fn show_the_other(socket: &Path) -> io::Result<()> {
    let until = Instant::now() + Duration::from_secs(1);
    loop {
        match UnixStream::connect(socket).and_then(|mut s| s.write_all(SHOW)) {
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            done => return done,
        }
    }
}

/// Écoute des lancements suivants, fermée (place libérée) à sa destruction :
/// le processus peut encore durer quelques secondes après la fenêtre (modèle
/// local en chargement), un nouveau lancement ne doit pas tomber sur lui.
pub struct Serving {
    stop: Arc<AtomicBool>,
    socket: PathBuf,
    lock: Option<File>,
    join: Option<JoinHandle<()>>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Réveille l'attente de connexion.
        let _ = UnixStream::connect(&self.socket);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        let _ = remove(&self.socket);
        // Après le socket : le lancement suivant ne doit pas voir le sien ôté.
        self.lock.take();
    }
}

/// Écoute les lancements suivants ; `show` à chaque demande.
pub fn serve(listening: Listening, show: impl Fn() + Send + 'static) -> Option<Serving> {
    let Listening {
        listener,
        socket,
        _lock: lock,
    } = listening;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = stream else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let mut buf = [0u8; 16];
                if stream
                    .read(&mut buf)
                    .is_ok_and(|n| buf[..n].starts_with(SHOW))
                {
                    show();
                }
            }
        });
    match spawned {
        Ok(join) => Some(Serving {
            stop,
            socket,
            lock: Some(lock),
            join: Some(join),
        }),
        Err(e) => {
            eprintln!("voxbridge : lancements suivants non écoutés ({e})");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_differ_by_configuration_and_are_short() {
        assert_ne!(fnv1a(b"/home/a/.config"), fnv1a(b"/home/b/.config"));
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        // Bien sous la limite de 108 octets d'un chemin de socket, dossier compris.
        assert!(name().len() < 64);
    }
    #[test]
    fn a_second_launch_shows_the_first_until_it_ends() {
        let dir = std::env::temp_dir().join(format!("voxbridge-instance-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Resté là après un plantage.
        fs::write(dir.join("essai.sock"), "").unwrap();
        let Claim::First(listening) = claim_in(&dir, "essai") else {
            panic!("la place est libre");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let serving = serve(listening, move || {
            let _ = tx.send(());
        })
        .unwrap();
        assert!(matches!(claim_in(&dir, "essai"), Claim::AlreadyRunning));
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(serving);
        assert!(!dir.join("essai.sock").exists());
        assert!(matches!(claim_in(&dir, "essai"), Claim::First(_)));
        fs::remove_dir_all(&dir).unwrap();
    }
}
