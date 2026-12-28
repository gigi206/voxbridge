//! d3-mini sur cette machine pour le tri (`voxbridge_core::local_decision`) :
//! lancé avec l'assistant quand rien ne répond à son adresse, arrêté avec
//! lui, par [`crate::llama`]. Le fichier d'un autre programme (GGUF du garde
//! d'opencode) sert tel quel : jamais copié, déplacé ni supprimé. Sinon,
//! voxbridge télécharge le sien (version épinglée, SHA-256 vérifié). Un seul
//! d3-mini à la fois : même port que le garde, et rien n'est lancé si quelque
//! chose y répond. Le serveur meurt avec le fil qui l'a lancé : celui de
//! l'assistant, qui vit autant que lui.

use std::net::{SocketAddr, TcpStream};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use voxbridge_core::local_decision::{
    self, GGUF_NAME, GGUF_SHA256, GGUF_SIZE, KNOWN_GGUF_SIZES, VRAM_NEEDED_MIB,
};
use voxbridge_core::sync::LockExt as _;

use crate::i18n::tr;
use crate::llama::{self, Launched, Loading, OwnGguf, Trial, last_log_line, launch};

/// Attente de `/health` avant de le dire en retard (chargement mesuré :
/// quelques secondes).
const READY_LATE: Duration = Duration::from_secs(180);
/// Intervalle entre deux questions à `/health` pendant le chargement.
const READY_POLL: Duration = Duration::from_millis(500);

/// Modèle téléchargé par voxbridge.
pub const GGUF: OwnGguf = OwnGguf {
    folder: "d3-mini",
    file: &[(GGUF_NAME, GGUF_SIZE, GGUF_SHA256)],
    url: local_decision::gguf_url,
};

/// GGUF de d3-mini d'un autre programme (dossier du garde d'opencode,
/// `D3_HOME` compris), à la taille d'une version publiée.
pub fn foreign_gguf() -> Option<PathBuf> {
    let mut homes = Vec::new();
    // Absolu : le serveur ne tourne pas dans le dossier de voxbridge.
    if let Some(home) = std::env::var_os("D3_HOME")
        && let Ok(home) = std::path::absolute(home)
    {
        homes.push(home);
    }
    if let Some(data) = voxbridge_paths::data_home() {
        homes.push(data.join("opencode-guard"));
    }
    homes
        .into_iter()
        .map(|h| h.join("models/ggml-org/d3-mini").join(GGUF_NAME))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && KNOWN_GGUF_SIZES.contains(&m.len()))
        })
}

/// GGUF de d3-mini servi : celui de voxbridge, sinon celui d'un autre
/// programme.
pub fn find_gguf() -> Option<PathBuf> {
    GGUF.path().or_else(foreign_gguf)
}

/// Quelque chose écoute déjà sur ce port.
fn answering(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

pub enum Start {
    Running(LocalServer),
    /// Quelque chose répond déjà sur le port (le garde, par exemple) : rien
    /// n'est lancé.
    Answering,
    Failed(String),
}

/// Lance d3-mini sur `127.0.0.1:<port>`, sauf si quelque chose y répond.
pub fn start(port: u16) -> Start {
    if answering(port) {
        return Start::Answering;
    }
    let Some(gguf) = find_gguf() else {
        return Start::Failed(tr!("assistant_local_server.it_isnt_downloaded").into());
    };
    let what = tr!("assistant_local_server.triage");
    let launched = launch("d3-mini", VRAM_NEEDED_MIB, what, |device| {
        local_decision::server_args(&gguf, port, device)
    });
    match launched {
        Ok(server) => {
            llama::port::launched(port, server.child.id(), server.key.clone());
            Start::Running(LocalServer::watch(server, port))
        }
        Err(why) => Start::Failed(why),
    }
}

/// Le serveur prêt sur `port` connaît l'adresse du tri : une version trop
/// ancienne de llama.cpp charge peut-être le modèle sans savoir juger.
fn decides(agent: &ureq::Agent, port: u16, key: &str) -> bool {
    let url = format!("http://127.0.0.1:{port}/v1/systemone");
    let asked = agent
        .post(&url)
        .header("Authorization", format!("Bearer {key}"))
        .content_type("application/json")
        .send("{}");
    // Une question vide se refuse autrement (400).
    asked.map_or(true, |answer| answer.status() != 404)
}

/// d3-mini lancé par voxbridge ; arrêté quand il est lâché.
pub struct LocalServer {
    trial: Trial,
    child: Child,
    port: u16,
    /// `/health` a répondu : le serveur peut juger.
    ready: Arc<AtomicBool>,
    /// Fin de l'attente de `/health`.
    done: Arc<AtomicBool>,
    /// Mémoire qui lui est promise tant qu'il se charge : rendue dès qu'il
    /// répond ou s'arrête, sans attendre le fil qui le guette.
    loading: Arc<Mutex<Option<Loading>>>,
    log: Option<PathBuf>,
    started: Instant,
    ended: bool,
    announced: bool,
    late: bool,
}

impl LocalServer {
    fn watch(server: Launched, port: u16) -> Self {
        let Launched {
            trial,
            child,
            log,
            key,
            loading,
        } = server;
        let ready = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let loading = Arc::new(Mutex::new(Some(loading)));
        let (r, d, held) = (ready.clone(), done.clone(), loading.clone());
        let (tried, pid) = (trial.clone(), child.id());
        let spawned = std::thread::Builder::new()
            .name("d3-mini-pret".into())
            .spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(1)))
                    .http_status_as_error(false)
                    .max_redirects(0)
                    .proxy(None)
                    .build()
                    .into();
                let url = format!("http://127.0.0.1:{port}/health");
                while !d.load(Ordering::Relaxed) {
                    if agent.get(&url).call().is_ok_and(|r| r.status() == 200) {
                        held.locked().take();
                        // Un autre programme a pu prendre le port.
                        if llama::port::listens(pid, port) {
                            tried.judged(decides(&agent, port, &key));
                        }
                        r.store(true, Ordering::Relaxed);
                        return;
                    }
                    std::thread::sleep(READY_POLL);
                }
            });
        if spawned.is_err() {
            // Sans attente : jugé tout de suite (échecs comptés comme ailleurs).
            loading.locked().take();
            ready.store(true, Ordering::Relaxed);
        }
        Self {
            trial,
            child,
            port,
            ready,
            done,
            loading,
            log,
            started: Instant::now(),
            ended: false,
            announced: false,
            late: false,
        }
    }

    /// Prêt à juger ; d'ici là, le tri le saute.
    pub fn ready(&self) -> Arc<AtomicBool> {
        self.ready.clone()
    }

    /// Ce qui a changé depuis le dernier appel : prêt, en retard, arrêté.
    pub fn poll(&mut self) -> Option<String> {
        if self.ended {
            return None;
        }
        if let Ok(Some(status)) = self.child.try_wait() {
            self.ended = true;
            self.done.store(true, Ordering::Relaxed);
            self.loading.locked().take();
            if !self.ready.load(Ordering::Relaxed) {
                self.trial.exited(status);
            }
            // Plus d'attente : jugé comme un autre serveur (pause après trois
            // échecs ; un autre serveur qui prend le port sert).
            self.ready.store(true, Ordering::Relaxed);
            return Some(self.ended_message(status));
        }
        if !self.announced && self.ready.load(Ordering::Relaxed) {
            self.announced = true;
            let time = crate::i18n::seconds(self.started.elapsed().as_secs_f64(), 0);
            return Some(tr!("assistant_local_server.d3_mini_ready"));
        }
        if !self.announced && !self.late && self.started.elapsed() >= READY_LATE {
            self.late = true;
            let min = READY_LATE.as_secs() / 60;
            return Some(tr!("assistant_local_server.d3_mini_still_not_ready_after"));
        }
        None
    }

    fn ended_message(&self, status: ExitStatus) -> String {
        match status.signal() {
            Some(signal) => {
                let port = self.port;
                tr!("assistant_local_server.d3_mini_stopped_from_outside")
            }
            None => {
                let why = last_log_line(self.log.as_deref()).map_or(String::new(), |line| {
                    format!("{}{line}", crate::i18n::colon())
                });
                tr!("assistant_local_server.d3_mini_stopped_lines_kept_without")
            }
        }
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if !self.ended && matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        self.loading.locked().take();
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use voxbridge_fetch::DownloadProgress;

    use super::*;
    use crate::llama::{download_server, own_server};
    use crate::services::http::testing::{http, serve};

    /// Lâché avant d'avoir répondu : sa mémoire est rendue aussitôt, le
    /// suivant peut se lancer.
    #[test]
    fn a_dropped_server_gives_its_memory_back_at_once() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = std::process::Command::new("sleep").arg("30").spawn();
        let loading = Loading::for_test();
        let held = loading.held();
        let server = Launched {
            trial: Trial::new("d3-mini", "sleep".into()),
            child: child.unwrap(),
            log: None,
            key: String::new(),
            loading,
        };
        let server = LocalServer::watch(server, port);
        assert!(held());
        drop(server);
        assert!(!held());
    }

    /// Un llama.cpp d'avant le tri ne connaît pas son adresse ; un autre refuse
    /// la question vide.
    #[test]
    fn a_server_older_than_the_triage_is_told_apart() {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        for (status, knows) in [("404 Not Found", false), ("400 Bad Request", true)] {
            let (url, asked) = serve(vec![http(status, "", "{}")]);
            let port = url.rsplit(':').next().unwrap();
            let port = port.trim_end_matches("/v1").parse().unwrap();
            assert_eq!(decides(&agent, port, "cle"), knows, "{status}");
            let asked = asked.recv().unwrap();
            assert!(asked.head.starts_with("POST /v1/systemone "));
            assert_eq!(asked.body_text(), "{}");
        }
        // Sans réponse, rien n'est dit.
        assert!(decides(&agent, 1, "cle"));
    }

    /// Essai réel des boutons Télécharger : `VOXBRIDGE_TEST_D3_DOWNLOAD=
    /// modele,serveur` (ou l'un des deux).
    #[test]
    #[ignore = "télécharge d3-mini (3,7 Go) et llama.cpp (35 Mo) dans ~/.cache/voxbridge"]
    fn download_on_this_machine() {
        let what = std::env::var("VOXBRIDGE_TEST_D3_DOWNLOAD").expect("modele,serveur");
        let cancel = AtomicBool::new(false);
        for item in what.split(',') {
            let t0 = Instant::now();
            let mut tenth = u64::MAX;
            let mut progress = |p: &DownloadProgress| {
                let percent = p.done * 100 / p.total.max(1);
                if percent / 10 != tenth {
                    tenth = percent / 10;
                    println!("{item} : {percent} % ({})", p.file);
                }
            };
            let result = match item {
                "modele" => GGUF.download(&mut progress, &cancel),
                "serveur" => download_server(&mut progress, &cancel),
                other => panic!("{other} : modele ou serveur"),
            };
            println!("{item} : {result:?} en {:.0} s", t0.elapsed().as_secs_f64());
            result.unwrap();
        }
        println!("modèle : {:?}\nserveur : {:?}", GGUF.path(), own_server());
    }

    /// Essai réel de Supprimer (même appel que le bouton) : copies de
    /// voxbridge retirées, fichiers d'autres programmes intacts.
    #[test]
    #[ignore = "supprime d3-mini et llama.cpp de ~/.cache/voxbridge"]
    fn remove_on_this_machine() {
        // Demandé explicitement : `cargo test -- --ignored` ne supprime rien.
        if std::env::var("VOXBRIDGE_TEST_D3_REMOVE").as_deref() != Ok("1") {
            return println!("VOXBRIDGE_TEST_D3_REMOVE=1 pour supprimer");
        }
        let foreign = foreign_gguf();
        for place in [GGUF.place(), llama::place()].into_iter().flatten() {
            let freed = place.remove().unwrap();
            println!("{} : {freed} octets libérés", place.dir().display());
        }
        assert!(GGUF.path().is_none() && own_server().is_none());
        assert_eq!(foreign_gguf(), foreign);
    }

    /// Essai réel : `VOXBRIDGE_TEST_D3_PORT=8899` (garde en marche : « répond
    /// déjà ») ; port libre, carte libre : lancé, une réplique jugée, puis
    /// arrêté. `VOXBRIDGE_TEST_D3_HOLD` : secondes à garder le serveur
    /// (essai de `kill -9` du test).
    #[test]
    #[ignore = "lance llama-server sur cette machine"]
    fn start_on_this_machine() {
        use voxbridge_core::config::{DecisionEndpoint, TriageProtocol};

        let port: u16 = std::env::var("VOXBRIDGE_TEST_D3_PORT")
            .expect("port")
            .parse()
            .unwrap();
        let ep = DecisionEndpoint {
            protocol: TriageProtocol::SystemOne,
            base_url: format!("http://127.0.0.1:{port}/v1"),
            model: voxbridge_core::offers::LOCAL_DECISION_MODEL.into(),
            threshold: 30,
            service: None,
            keyless: false,
        };
        let mut server = match start(port) {
            Start::Answering => {
                // Serveur d'un autre : jugé après la question neutre.
                let client = super::super::triage::TriageClient::new(&ep, None);
                return println!("répond déjà sur {port} : {:?}", client.judge("x"));
            }
            Start::Failed(why) => return println!("impossible : {why}"),
            Start::Running(server) => server,
        };
        let t0 = Instant::now();
        while !server.ready().load(Ordering::Relaxed) {
            if let Some(m) = server.poll() {
                println!("{m}");
            }
            assert!(t0.elapsed() < Duration::from_secs(120), "pas prêt en 2 min");
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("{}", server.poll().unwrap_or_default());
        let client = super::super::triage::TriageClient::new(&ep, None);
        let state = voxbridge_core::assistant::triage_text(
            &[],
            "Inter",
            "Au fait, c'est quoi la capitale de l'Australie ?",
        );
        for _ in 0..3 {
            let t = Instant::now();
            let p = client.judge(&state).unwrap();
            println!("jugée : {p:.2} en {} ms", t.elapsed().as_millis());
        }
        if let Ok(hold) = std::env::var("VOXBRIDGE_TEST_D3_HOLD") {
            println!("gardé {hold} s (PID {})", server.child.id());
            std::thread::sleep(Duration::from_secs(hold.parse().unwrap()));
        }
        let pid = server.child.id();
        drop(server);
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "toujours là");
        println!("arrêté (PID {pid})");
    }
}
