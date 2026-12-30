//! Qui écoute sur un port de cette machine, avant de lui envoyer des
//! répliques : un autre programme peut occuper le port d'un serveur local.
//! Un serveur lancé par voxbridge doit être son processus, et porte une clé
//! tirée à chaque lancement ; un serveur déjà là (celui du garde d'opencode)
//! doit appartenir à root, ou à l'utilisateur hors de tout bac à sable, et
//! répondre à une question neutre au format du tri.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use voxbridge_core::sync::LockExt as _;

/// Serveurs lancés par voxbridge, par port.
fn ours() -> &'static Mutex<HashMap<u16, (u32, String)>> {
    static OURS: OnceLock<Mutex<HashMap<u16, (u32, String)>>> = OnceLock::new();
    OURS.get_or_init(Mutex::default)
}

/// Sockets d'un serveur déjà là qui ont répondu comme un serveur du tri.
fn admitted() -> &'static Mutex<HashSet<u64>> {
    static ADMITTED: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();
    ADMITTED.get_or_init(Mutex::default)
}

/// Clé d'un serveur lancé, imprévisible.
pub fn random_key() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Le processus `pid`, lancé sur `port` avec la clé `key`.
pub fn launched(port: u16, pid: u32, key: String) {
    ours().locked().insert(port, (pid, key));
}

/// Clé du serveur que voxbridge a lancé sur `port`.
pub fn key_for(port: u16) -> Option<String> {
    ours().locked().get(&port).map(|(_, key)| key.clone())
}

/// Le port `port` de cette machine est écouté par le processus `pid`.
pub fn listens(pid: u32, port: u16) -> bool {
    listener(port).is_some_and(|(_, inode)| owns(pid, inode))
}

/// On peut envoyer des répliques à `port` ; `probe` : une question neutre au
/// serveur déjà là, posée une fois par socket.
pub fn may_receive(port: u16, probe: impl FnOnce() -> bool) -> bool {
    // Personne n'écoute : la requête échoue, rien ne part.
    let Some((uid, inode)) = listener(port) else {
        return true;
    };
    let launched = ours().locked().get(&port).map(|(pid, _)| *pid);
    if launched.is_some_and(|pid| owns(pid, inode)) {
        return true;
    }
    if admitted().locked().contains(&inode) {
        return true;
    }
    if uid != 0 && !(Some(uid) == own_uid() && unconfined(inode)) {
        return false;
    }
    let answered = probe();
    if answered {
        admitted().locked().insert(inode);
    }
    answered
}

/// Essais : le faux serveur à `url` reçoit sans la question neutre, qui
/// prendrait l'une de ses réponses.
#[cfg(test)]
pub fn trust(url: &str) {
    let port = url.rsplit(':').next().and_then(|p| p.split('/').next());
    if let Some((_, inode)) = port.and_then(|p| p.parse().ok()).and_then(listener) {
        admitted().locked().insert(inode);
    }
}

fn own_uid() -> Option<u32> {
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

/// La socket `inode` est à des programmes qui voient les mêmes fichiers que
/// voxbridge. Une appli confinée (Flatpak, Snap) a le même utilisateur, et
/// souvent le réseau : elle pourrait renvoyer ailleurs ce qu'elle reçoit. Son
/// espace de fichiers la trahit ; un programme introuvable est refusé aussi.
fn unconfined(inode: u64) -> bool {
    let files = |pid: &str| fs::read_link(format!("/proc/{pid}/ns/mnt")).ok();
    let mine = files("self");
    let mut holders = fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|&pid| owns(pid, inode))
        .peekable();
    mine.is_some() && holders.peek().is_some() && holders.all(|pid| files(&pid.to_string()) == mine)
}

/// Propriétaire et socket de l'écoute sur `port` qu'une connexion à
/// 127.0.0.1 atteint.
fn listener(port: u16) -> Option<(u32, u64)> {
    let read = |path| fs::read_to_string(Path::new(path)).unwrap_or_default();
    listener_in(&read("/proc/net/tcp"), &read("/proc/net/tcp6"), port)
}

fn listener_in(tcp: &str, tcp6: &str, port: u16) -> Option<(u32, u64)> {
    // Adresses comme le noyau les écrit : 127.0.0.1 d'abord, puis toutes.
    const ADDRESSES: [&str; 4] = [
        "0100007F",
        "0000000000000000FFFF00000100007F",
        "00000000",
        "00000000000000000000000000000000",
    ];
    let port = format!("{port:04X}");
    let listening: Vec<(&str, u32, u64)> = tcp
        .lines()
        .chain(tcp6.lines())
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace().skip(1);
            let (address, at) = fields.next()?.split_once(':')?;
            // État 0A : en écoute.
            if at != port || fields.nth(1)? != "0A" {
                return None;
            }
            let uid = fields.nth(3)?.parse().ok()?;
            let inode = fields.nth(1)?.parse().ok()?;
            Some((address, uid, inode))
        })
        .collect();
    ADDRESSES.iter().find_map(|wanted| {
        listening
            .iter()
            .find(|(address, _, _)| address == wanted)
            .map(|&(_, uid, inode)| (uid, inode))
    })
}

/// Le processus `pid` tient la socket `inode`.
fn owns(pid: u32, inode: u64) -> bool {
    let socket = format!("socket:[{inode}]");
    fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
        fds.flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|to| to.to_str() == Some(&socket)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn the_listening_socket_is_read_from_the_kernel_table() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
                   0: 00000000:22C3 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 111 1\n\
                   1: 0100007F:22C3 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 222 1\n\
                   2: 0100007F:22C4 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 333 1\n";
        assert_eq!(listener_in(tcp, "", 0x22C3), Some((1000, 222)));
        assert_eq!(listener_in(tcp, "", 0x22C4), None);
        let tcp6 = "  sl  local_address remote_address st\n\
                    0: 00000000000000000000000000000000:22C5 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 444 1\n";
        assert_eq!(listener_in("", tcp6, 0x22C5), Some((0, 444)));
    }

    #[test]
    fn only_the_process_that_listens_owns_the_port() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(listens(std::process::id(), port));
        assert!(!listens(1, port));
        drop(listener);
        assert!(!listens(std::process::id(), port));
    }

    /// Une appli confinée, du même utilisateur, ne reçoit rien : la question
    /// neutre ne lui est même pas posée. Demande `bwrap` et `python3`.
    #[test]
    #[ignore = "bac à sable"]
    fn a_confined_app_receives_nothing() {
        const LISTEN: &str = "import socket, sys, time\n\
            s = socket.create_server((\"127.0.0.1\", 0))\n\
            print(s.getsockname()[1], flush=True)\n\
            time.sleep(60)";
        for confined in [false, true] {
            let python = ["/usr/bin/python3", "-I", "-c", LISTEN];
            let bwrap = ["bwrap", "--die-with-parent", "--dev-bind", "/", "/"];
            let command: Vec<&str> = bwrap
                .into_iter()
                .filter(|_| confined)
                .chain(python)
                .collect();
            let mut app = std::process::Command::new(command[0])
                .args(&command[1..])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut said = String::new();
            let mut out = std::io::BufReader::new(app.stdout.take().unwrap());
            std::io::BufRead::read_line(&mut out, &mut said).unwrap();
            let port = said.trim().parse().unwrap();
            let mut asked = false;
            let may = may_receive(port, || {
                asked = true;
                true
            });
            app.kill().unwrap();
            app.wait().unwrap();
            assert_eq!((may, asked), (!confined, !confined));
        }
    }

    /// Un serveur déjà là doit répondre à la question neutre ; la réponse
    /// vaut pour sa socket.
    #[test]
    fn a_server_that_was_there_must_answer_like_a_triage_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(!may_receive(port, || false));
        assert!(may_receive(port, || true));
        assert!(may_receive(port, || false));
        launched(port, std::process::id(), "k".into());
        assert!(may_receive(port, || false));
        assert_eq!(key_for(port).as_deref(), Some("k"));
    }

    #[test]
    fn keys_differ() {
        let (a, b) = (random_key().unwrap(), random_key().unwrap());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }
}
