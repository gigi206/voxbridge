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
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::settings;

/// Demande envoyée par un nouveau lancement.
const SHOW: &[u8] = b"afficher\n";
/// Réponse d'un voxbridge qui se ferme : sa place est bientôt libre. Sinon il
/// raccroche sans rien dire.
const CLOSING: &[u8] = b"fermeture\n";

/// Temps laissé à l'autre pour prendre l'appel (lancé au même instant, il a le
/// verrou un peu avant le socket), puis pour y répondre.
const ANSWER_LIMIT: Duration = Duration::from_secs(1);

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
    let (start, mut limit) = (Instant::now(), ANSWER_LIMIT);
    loop {
        match lock.try_lock() {
            Ok(()) => return take(socket, lock),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Claim::Unchecked(e.to_string()),
        }
        let trouble = match call(&socket) {
            Ok(Answer::Shown) => return Claim::AlreadyRunning,
            Ok(Answer::Closing) => {
                if limit == ANSWER_LIMIT {
                    eprintln!("voxbridge se ferme : ce lancement attend qu'il ait fini");
                    limit = crate::end::QUIT_GUARD;
                }
                "il n'a pas fini de se fermer".to_owned()
            }
            Err(e) => e.to_string(),
        };
        if start.elapsed() >= limit {
            return Claim::Unchecked(format!("voxbridge déjà ouvert injoignable : {trouble}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Le verrou est à nous : un socket resté là ne répond plus à personne.
fn take(socket: PathBuf, lock: File) -> Claim {
    match remove(&socket).and_then(|()| UnixListener::bind(&socket)) {
        Ok(listener) => Claim::First(Listening {
            listener,
            socket,
            _lock: lock,
        }),
        Err(e) => Claim::Unchecked(e.to_string()),
    }
}

fn remove(socket: &Path) -> io::Result<()> {
    match fs::remove_file(socket) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

enum Answer {
    Shown,
    Closing,
}

/// Demande au voxbridge déjà ouvert de se montrer.
fn call(socket: &Path) -> io::Result<Answer> {
    let mut stream = UnixStream::connect(socket)?;
    stream.write_all(SHOW)?;
    stream.set_read_timeout(Some(ANSWER_LIMIT))?;
    let mut answer = Vec::new();
    match stream.read_to_end(&mut answer) {
        // Il démarre encore : la demande l'attend, il y répondra en ouvrant sa
        // fenêtre.
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
        // Coupée : il s'est fermé entre-temps.
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    Ok(match answer.as_slice() {
        CLOSING => Answer::Closing,
        _ => Answer::Shown,
    })
}

/// Écoute des lancements suivants, fermée (place libérée) à sa destruction :
/// le processus peut encore durer quelques secondes après (modèle local en
/// chargement), un nouveau lancement ne doit pas tomber sur lui.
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

/// Écoute les lancements suivants ; `show` à chaque demande, `false` si la
/// fenêtre se ferme : le lancement attend alors la place.
pub fn serve(listening: Listening, show: impl Fn() -> bool + Send + 'static) -> Option<Serving> {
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
                let stopped = stopped.load(Ordering::SeqCst);
                let mut stream = match stream {
                    Ok(stream) => stream,
                    Err(_) if stopped => return,
                    Err(_) => continue,
                };
                if stopped {
                    let _ = stream.write_all(CLOSING);
                    return;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let mut buf = [0u8; 16];
                let asked = stream
                    .read(&mut buf)
                    .is_ok_and(|n| buf[..n].starts_with(SHOW));
                if asked && !show() {
                    let _ = stream.write_all(CLOSING);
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

    /// Relancé pendant la fermeture : il attend la place, sans appeler une
    /// fenêtre qui disparaît.
    #[test]
    fn a_launch_during_the_close_waits_for_its_place() {
        let dir = std::env::temp_dir().join(format!("voxbridge-fermeture-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let Claim::First(listening) = claim_in(&dir, "essai") else {
            panic!("la place est libre");
        };
        let serving = serve(listening, || false).unwrap();
        let start = Instant::now();
        let closing = std::thread::spawn(move || {
            // Plus que le délai laissé à une réponse.
            std::thread::sleep(ANSWER_LIMIT + Duration::from_millis(300));
            drop(serving);
        });
        assert!(matches!(claim_in(&dir, "essai"), Claim::First(_)));
        assert!(start.elapsed() > ANSWER_LIMIT);
        closing.join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Relancé pendant un démarrage lent : pas de seconde fenêtre, et la
    /// première se montre dès qu'elle écoute.
    #[test]
    fn a_launch_during_a_slow_start_does_not_open_a_second_window() {
        let dir = std::env::temp_dir().join(format!("voxbridge-lent-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let Claim::First(listening) = claim_in(&dir, "essai") else {
            panic!("la place est libre");
        };
        assert!(matches!(claim_in(&dir, "essai"), Claim::AlreadyRunning));
        let (tx, rx) = std::sync::mpsc::channel();
        let serving = serve(listening, move || {
            let _ = tx.send(());
            true
        });
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(serving);
        fs::remove_dir_all(&dir).unwrap();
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
            true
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
