//! Fin du processus quand la fermeture ordinaire ne peut pas aboutir :
//! serveur X disparu, arrêt qui n'en finit pas. `exit` ne convient pas : il
//! détruit d'abord la boucle de la fenêtre, qui attend sans fin un serveur X
//! mort (libX11, `XDestroyIC`), un cœur occupé, et SIGTERM n'y fait rien.

use std::time::Duration;

use rustix::process::{Signal, getpid, kill_process};
use x11rb::connection::Connection as _;
use x11rb::errors::ConnectionError;

/// Temps laissé, serveur X disparu, à ce qui se fait encore avant la fin.
const LAST_WORDS: Duration = Duration::from_secs(3);

/// Termine le processus sur-le-champ, sans destructeurs ni `atexit`. Ce qu'il
/// a lancé s'arrête de lui-même : fenêtres d'appoint (leur entrée se ferme),
/// llama-server (`setpriv --pdeathsig`).
pub fn now() -> ! {
    // SIGKILL sur soi ne rend pas la main ; `abort` si le noyau le refusait.
    let _ = kill_process(getpid(), Signal::KILL);
    std::process::abort()
}

/// Termine le processus s'il n'a pas fini de lui-même d'ici `limit`.
pub fn within(limit: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        now();
    });
}

/// Le serveur X disparu, fait `last` (au plus [`LAST_WORDS`]) puis termine le
/// processus. Il y faut sa propre connexion : le fil de la fenêtre, lui, est
/// retenu par libX11.
pub fn when_x_server_dies(last: impl FnOnce() + Send + 'static) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    std::thread::spawn(move || {
        let Ok((x, _)) = x11rb::connect(None) else {
            return;
        };
        loop {
            match x.wait_for_event() {
                Ok(_) => {}
                Err(ConnectionError::IoError(_)) => break,
                Err(e) => {
                    eprintln!("voxbridge : serveur X non surveillé ({e})");
                    return;
                }
            }
        }
        within(LAST_WORDS);
        eprintln!("voxbridge : le serveur X a disparu, arrêt");
        last();
        now();
    });
}
