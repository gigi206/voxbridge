//! Une seule fenêtre de voxbridge par configuration. La croix cache la
//! fenêtre (absente alors du dock) : un nouveau lancement (menu, dock,
//! terminal) réaffiche celle qui tourne déjà puis s'arrête, au lieu d'ouvrir
//! un second voxbridge (seconde icône, raccourci de dictée en double).
//!
//! Socket Unix abstrait : rien sur le disque, libéré par le noyau à la fin du
//! processus, même après un plantage. Son nom dépend du dossier de
//! configuration (une configuration d'essai a sa propre fenêtre).

use std::io::{Read as _, Write as _};
use std::os::linux::net::SocketAddrExt as _;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::time::Duration;

use crate::settings;

/// Demande envoyée par un nouveau lancement.
const SHOW: &[u8] = b"afficher\n";

pub enum Claim {
    /// Premier lancement : écouter les suivants avec [`serve`].
    First(UnixListener),
    /// Un voxbridge tournait déjà : sa fenêtre est réaffichée.
    AlreadyRunning,
    /// Vérification impossible : on continue sans.
    Unchecked(String),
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
    let addr = match SocketAddr::from_abstract_name(name().as_bytes()) {
        Ok(addr) => addr,
        Err(e) => return Claim::Unchecked(e.to_string()),
    };
    match UnixListener::bind_addr(&addr) {
        Ok(listener) => Claim::First(listener),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            match UnixStream::connect_addr(&addr).and_then(|mut s| s.write_all(SHOW)) {
                Ok(()) => Claim::AlreadyRunning,
                Err(e) => Claim::Unchecked(format!("voxbridge déjà ouvert injoignable : {e}")),
            }
        }
        Err(e) => Claim::Unchecked(e.to_string()),
    }
}

/// Écoute les lancements suivants ; `show` à chaque demande.
pub fn serve(listener: UnixListener, show: impl Fn() + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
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
    if let Err(e) = spawned {
        eprintln!("voxbridge : lancements suivants non écoutés ({e})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_differ_by_configuration_and_are_short() {
        assert_ne!(fnv1a(b"/home/a/.config"), fnv1a(b"/home/b/.config"));
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        // Bien sous la limite de 108 octets des adresses Unix.
        assert!(name().len() < 64);
    }
}
