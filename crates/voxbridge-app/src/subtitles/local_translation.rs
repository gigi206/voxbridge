//! Sous-titres traduits sur cette machine : Hy-MT3 servi par `llama-server`,
//! lancé avec la voie et arrêté avec elle, et la traduction en direct de
//! [`voxbridge_core::local_translation::Streaming`] dans son propre fil.
//! Le modèle se télécharge dans les Options (version épinglée, SHA-256
//! vérifié) ; llama.cpp est celui de l'assistant.

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use voxbridge_core::local_translation::{
    self as mt, GGUF_NAME, GGUF_SHA256, GGUF_SIZE, Job, Streaming, VRAM_NEEDED_MIB,
};
use voxbridge_core::stt::SttEvent;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedFile};

use crate::assistant::local_server;

const GGUF_FILES: [PinnedFile; 1] = [(GGUF_NAME, GGUF_SIZE, GGUF_SHA256)];
/// Attente du serveur (chargement mesuré : 2 à 4 s).
const READY_WAIT: Duration = Duration::from_secs(120);
/// Une traduction ne dure jamais si longtemps (0,2 s mesurées).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Jetons d'une traduction au plus (les phrases font moins de 60 mots).
const MAX_TOKENS: u32 = 256;

/// Dossier du modèle téléchargé par voxbridge.
pub fn own_gguf_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/voxbridge/models/hy-mt3"))
}

/// Modèle téléchargé, complet.
pub fn own_gguf() -> Option<PathBuf> {
    own_gguf_dir()
        .filter(|d| voxbridge_fetch::is_complete(d, &GGUF_FILES))
        .map(|d| d.join(GGUF_NAME))
}

/// Taille à télécharger, puis sur le disque.
pub const GGUF_SIZES: (u64, u64) = (GGUF_SIZE, GGUF_SIZE);

/// Télécharge le modèle (version épinglée, SHA-256 vérifié).
pub fn download_gguf(
    progress: &mut dyn FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let dir = own_gguf_dir().ok_or("dossier personnel introuvable")?;
    voxbridge_fetch::install(
        &dir,
        &GGUF_FILES,
        |_| mt::gguf_url(),
        Vec::new,
        progress,
        cancel,
        FetchLimits::DEFAULT,
    )
}

/// Ce qui manque pour traduire en local vers `target` ; rien : possible.
pub fn missing(target: &voxbridge_core::config::Lang) -> Option<String> {
    if mt::target_name(target).is_none() {
        return Some(format!(
            "Hy-MT3 ne traduit pas vers « {} »",
            target.as_str()
        ));
    }
    if own_gguf().is_none() {
        return Some(
            "modèle de traduction Hy-MT3 absent : à télécharger dans « Modèles et services »"
                .into(),
        );
    }
    // La carte d'abord : sans elle, « Télécharger » est grisé.
    if let Err(why) = local_server::card_fits_for(VRAM_NEEDED_MIB) {
        return Some(why);
    }
    if !local_server::usable_server_exists() {
        return Some(
            "llama.cpp absent ou sans la carte NVIDIA : à télécharger dans « Modèles et services »"
                .into(),
        );
    }
    None
}

/// Traducteur d'une voie : reçoit les événements de la reconnaissance
/// vocale, rend le français (et les autres événements tels quels).
pub struct LocalTranslator {
    input: Option<Sender<SttEvent>>,
    output: Receiver<SttEvent>,
    join: Option<JoinHandle<()>>,
    /// Du texte d'origine est passé sans traduction (serveur absent ou en
    /// panne) ; mis avant l'envoi de ce texte.
    untranslated: Arc<AtomicBool>,
}

impl LocalTranslator {
    /// Lance le serveur et le fil de traduction vers `target`. Le serveur
    /// meurt avec ce fil.
    pub fn start(target: &voxbridge_core::config::Lang) -> Result<Self, String> {
        let name = mt::target_name(target)
            .ok_or_else(|| format!("Hy-MT3 ne traduit pas vers « {} »", target.as_str()))?;
        let gguf = own_gguf().ok_or("modèle de traduction Hy-MT3 absent")?;
        let (input, rx) = mpsc::channel();
        let (tx, output) = mpsc::channel();
        let untranslated = Arc::new(AtomicBool::new(false));
        let flag = untranslated.clone();
        let join = std::thread::Builder::new()
            .name("traduction-locale".into())
            .spawn(move || Worker::new(name, rx, tx, flag).run(gguf))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            input: Some(input),
            output,
            join: Some(join),
            untranslated,
        })
    }

    pub fn feed(&self, events: Vec<SttEvent>) {
        if let Some(input) = &self.input {
            for event in events {
                let _ = input.send(event);
            }
        }
    }

    /// Du texte d'origine est passé sans traduction : vrai avant que ce
    /// texte n'arrive par [`Self::poll`].
    pub fn untranslated(&self) -> bool {
        self.untranslated.load(Ordering::Relaxed)
    }

    /// Français et avis reçus depuis le dernier appel.
    pub fn poll(&self) -> Vec<SttEvent> {
        self.output.try_iter().collect()
    }

    /// Fin de la voie : traductions en attente faites (au plus `wait`), puis
    /// serveur arrêté.
    pub fn finish(mut self, wait: Duration) -> Vec<SttEvent> {
        self.input = None;
        let deadline = Instant::now() + wait;
        let mut out = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(left) {
                Ok(event) => out.push(event),
                Err(_) => break,
            }
        }
        // Fil fini (sortie fermée) ou délai passé : il s'arrêtera seul.
        if let Some(join) = self.join.take()
            && join.is_finished()
        {
            let _ = join.join();
        }
        out
    }
}

struct Worker {
    target: &'static str,
    input: Receiver<SttEvent>,
    output: Sender<SttEvent>,
    streaming: Streaming,
    closed: bool,
    untranslated: Arc<AtomicBool>,
}

/// Port libre de cette machine.
fn free_port() -> Option<u16> {
    TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .ok()
}

impl Worker {
    fn new(
        target: &'static str,
        input: Receiver<SttEvent>,
        output: Sender<SttEvent>,
        untranslated: Arc<AtomicBool>,
    ) -> Self {
        Self {
            target,
            input,
            output,
            streaming: Streaming::new(),
            closed: false,
            untranslated,
        }
    }

    fn mark_untranslated(&self) {
        self.untranslated.store(true, Ordering::Relaxed);
    }

    fn notice(&self, message: String) {
        let _ = self.output.send(SttEvent::Notice(message));
    }

    /// Reçoit ce qui est arrivé (au plus `wait` d'attente s'il n'y a rien).
    fn receive(&mut self, wait: Duration) {
        let first = match self.input.recv_timeout(wait) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => return,
            Err(RecvTimeoutError::Disconnected) => {
                self.closed = true;
                return;
            }
        };
        let mut events = vec![first];
        loop {
            match self.input.try_recv() {
                Ok(event) => events.push(event),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.closed = true;
                    break;
                }
            }
        }
        for event in events {
            if let Some(other) = self.streaming.push(event) {
                let _ = self.output.send(other);
            }
        }
    }

    /// Sans traduction : tout passe tel quel jusqu'à la fin de la voie.
    fn pass_through(&mut self) {
        self.mark_untranslated();
        while let Ok(event) = self.input.recv() {
            let _ = self.output.send(event);
        }
    }

    fn run(mut self, gguf: PathBuf) {
        let Some(port) = free_port() else {
            self.notice(
                "traduction locale impossible (aucun port libre) : sous-titres sans traduction"
                    .into(),
            );
            return self.pass_through();
        };
        let started = Instant::now();
        let launched = local_server::launch("hy-mt3", VRAM_NEEDED_MIB, "la traduction", |device| {
            mt::server_args(&gguf, port, device)
        });
        let (mut child, log) = match launched {
            Ok(launched) => launched,
            Err(why) => {
                self.notice(format!(
                    "traduction locale impossible ({why}) : sous-titres sans traduction"
                ));
                return self.pass_through();
            }
        };
        let server = Server::new(port);
        // Chargement : ce qui arrive attend dans la file.
        loop {
            if server.healthy() {
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                let why = local_server::last_line(log.as_deref()).unwrap_or(status.to_string());
                self.notice(format!(
                    "traduction locale arrêtée ({why}) : sous-titres sans traduction"
                ));
                return self.drain_untranslated();
            }
            if started.elapsed() > READY_WAIT {
                self.notice(
                    "traduction locale pas prête au bout de 2 min : sous-titres sans traduction"
                        .into(),
                );
                stop(&mut child);
                return self.drain_untranslated();
            }
            self.receive(Duration::from_millis(200));
        }
        self.notice(format!(
            "traduction locale prête (Hy-MT3, {:.0} s)",
            started.elapsed().as_secs_f64()
        ));
        let mut failing = false;
        loop {
            if let Some(job) = self.streaming.next_job() {
                let fr = match server.translate(self.target, &job) {
                    Ok(fr) => {
                        failing = false;
                        fr
                    }
                    Err(why) => {
                        if !failing {
                            self.notice(format!(
                                "traduction locale : {why} ; phrase laissée telle quelle"
                            ));
                        }
                        failing = true;
                        self.mark_untranslated();
                        if let Ok(Some(_)) = child.try_wait() {
                            self.notice(
                                "serveur de traduction arrêté : sous-titres sans traduction".into(),
                            );
                            return self.drain_untranslated();
                        }
                        job.text.clone()
                    }
                };
                for event in self.streaming.done(&job, fr) {
                    let _ = self.output.send(event);
                }
                // Ce qui est arrivé pendant la traduction, sans attendre.
                self.receive(Duration::ZERO);
                continue;
            }
            if self.closed {
                break;
            }
            self.receive(Duration::from_millis(50));
        }
        stop(&mut child);
    }

    /// Serveur perdu : le texte en attente part tel quel, puis tout le reste.
    fn drain_untranslated(&mut self) {
        self.mark_untranslated();
        while let Some(job) = self.streaming.next_job() {
            let text = job.text.clone();
            for event in self.streaming.done(&job, text) {
                let _ = self.output.send(event);
            }
        }
        if !self.closed {
            self.pass_through();
        }
    }
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

struct Server {
    agent: ureq::Agent,
    base: String,
}

impl Server {
    fn new(port: u16) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self {
            agent,
            base: format!("http://127.0.0.1:{port}"),
        }
    }

    fn healthy(&self) -> bool {
        self.agent
            .get(&format!("{}/health", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(1)))
            .build()
            .call()
            .is_ok_and(|r| r.status() == 200)
    }

    /// Traduction gloutonne (les mots doivent se répéter d'une fois sur
    /// l'autre), début imposé compris.
    fn translate(&self, target: &str, job: &Job) -> Result<String, String> {
        if job.text.is_empty() {
            return Ok(String::new());
        }
        let body = json!({
            "prompt": mt::prompt(target, &job.text, &job.prefix),
            "temperature": 0,
            "top_k": 1,
            "n_predict": MAX_TOKENS,
            "cache_prompt": true,
        });
        let response = self
            .agent
            .post(&format!("{}/completion", self.base))
            .header("content-type", "application/json")
            .send(body.to_string())
            .map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let text = response
            .into_body()
            .read_to_string()
            .map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let value: Value =
            serde_json::from_str(&text).map_err(|_| "réponse illisible".to_owned())?;
        let content = value["content"].as_str().ok_or("réponse sans texte")?;
        Ok(mt::completed(&job.prefix, content))
    }
}
