//! Sous-titres traduits sur cette machine : Hy-MT3 servi par `llama-server`
//! et la traduction en direct de
//! [`voxbridge_core::local_translation::Streaming`] dans son propre fil. Un
//! seul serveur pour toute l'appli, quelle que soit la langue d'arrivée (elle
//! est dans la consigne) : lancé par le premier traducteur, arrêté avec le
//! dernier.
//! Le modèle se télécharge dans les Options (version épinglée, SHA-256
//! vérifié) ; llama.cpp est celui de l'assistant.

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use voxbridge_core::local_translation::{
    self as mt, GGUF_NAME, GGUF_SHA256, GGUF_SIZE, Job, Streaming, VRAM_NEEDED_MIB,
};
use voxbridge_core::stt::SttEvent;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedFile};

use crate::assistant::local_server;
use crate::i18n::{self, tr};
use crate::shared::{Held, OnDemand};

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
    let dir = own_gguf_dir().ok_or_else(i18n::no_home)?;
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
        return Some(no_target(target));
    }
    if own_gguf().is_none() {
        return Some(i18n::to_download(i18n::hy_mt3_model()));
    }
    // La carte d'abord : sans elle, « Télécharger » est grisé.
    if let Err(why) = local_server::card_fits_for(VRAM_NEEDED_MIB) {
        return Some(why);
    }
    if !local_server::usable_server_exists() {
        return Some(tr!(
            "llama.cpp absent ou sans la carte NVIDIA : à télécharger dans « Modèles et services »",
            "llama.cpp missing or without NVIDIA card support: download it in “Models and services”",
            "缺少 llama.cpp 或其不支持 NVIDIA 显卡：请在“模型与服务”中下载",
        )
        .into());
    }
    None
}

/// Traducteur d'une voie : reçoit les événements de la reconnaissance
/// vocale, rend le français (et les autres événements tels quels).
pub struct LocalTranslator {
    input: Option<Sender<SttEvent>>,
    output: Receiver<SttEvent>,
    join: Option<JoinHandle<()>>,
    /// Pourquoi du texte d'origine est passé sans traduction (serveur absent
    /// ou en panne), la première fois ; mis avant l'envoi de ce texte.
    failure: Arc<OnceLock<String>>,
}

/// Textes traduits d'un coup ([`LocalTranslator::translate_all`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Translations {
    /// Un par texte donné, dans l'ordre : traduit, ou d'origine s'il n'a pas
    /// pu l'être ; `None` : pas rendu.
    pub texts: Vec<Option<String>>,
    /// Pourquoi tout n'est pas traduit.
    pub failure: Option<String>,
}

impl Translations {
    /// Les textes bout à bout dans la langue `to`, seulement s'ils sont tous
    /// traduits.
    pub fn whole(self, to: &voxbridge_core::config::Lang) -> Result<String, String> {
        if let Some(why) = self.failure {
            return Err(why);
        }
        let mut out = String::new();
        for text in self.texts.into_iter().flatten() {
            mt::append(&mut out, &text, to);
        }
        Ok(out)
    }
}

impl LocalTranslator {
    /// Lance le serveur et le fil de traduction vers `target`. Le serveur
    /// meurt avec ce fil.
    pub fn start(target: &voxbridge_core::config::Lang) -> Result<Self, String> {
        let name = mt::target_name(target).ok_or_else(|| no_target(target))?;
        let gguf = own_gguf().ok_or_else(|| i18n::to_download(i18n::hy_mt3_model()))?;
        let (input, rx) = mpsc::channel();
        let (tx, output) = mpsc::channel();
        let failure = Arc::new(OnceLock::new());
        let first = failure.clone();
        let join = std::thread::Builder::new()
            .name("traduction-locale".into())
            .spawn(move || Worker::new(name, rx, tx, first).run(gguf))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            input: Some(input),
            output,
            join: Some(join),
            failure,
        })
    }

    /// Traduit ces textes et s'arrête là, au plus `wait` d'attente
    /// (chargement compris), sans plus attendre dès que `stop` le dit.
    pub fn translate_all(
        self,
        texts: Vec<String>,
        wait: Duration,
        stop: impl Fn() -> bool,
    ) -> Translations {
        let mut done = vec![None; texts.len()];
        self.feed(
            (0..)
                .zip(texts)
                .map(|(id, text)| SttEvent::Final {
                    id,
                    text,
                    start: None,
                    end: None,
                    provisional: false,
                })
                .collect(),
        );
        let failure = self.failure();
        for event in self.finish_unless(wait, stop) {
            if let SttEvent::Final { id, text, .. } = event
                && let Some(slot) = done.get_mut(id as usize)
            {
                *slot = Some(text);
            }
        }
        let failure = failure.get().cloned().or_else(|| {
            done.iter().any(Option::is_none).then(|| {
                tr!(
                    "pas de réponse à temps",
                    "no answer in time",
                    "未能及时响应",
                )
                .to_owned()
            })
        });
        Translations {
            texts: done,
            failure,
        }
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
        self.failure.get().is_some()
    }

    /// Pourquoi, lisible aussi après [`Self::finish`] ; vide : tout est
    /// traduit jusqu'ici.
    pub fn failure(&self) -> Arc<OnceLock<String>> {
        self.failure.clone()
    }

    /// Français et avis reçus depuis le dernier appel.
    pub fn poll(&self) -> Vec<SttEvent> {
        self.output.try_iter().collect()
    }

    /// Fin de la voie : traductions en attente faites (au plus `wait`), puis
    /// serveur arrêté.
    pub fn finish(self, wait: Duration) -> Vec<SttEvent> {
        self.finish_unless(wait, || false)
    }

    /// Comme [`Self::finish`], sans plus attendre dès que `stop` le dit.
    pub fn finish_unless(mut self, wait: Duration, stop: impl Fn() -> bool) -> Vec<SttEvent> {
        self.input = None;
        let deadline = Instant::now() + wait;
        let mut out = Vec::new();
        while !stop() {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(left.min(STOP_CHECK)) {
                Ok(event) => out.push(event),
                Err(mpsc::RecvTimeoutError::Timeout) if !left.is_zero() => {}
                Err(_) => break,
            }
        }
        // Abandonné : ce qui est déjà traduit reste.
        out.extend(self.output.try_iter());
        // Fil fini (sortie fermée) ou délai passé : il s'arrêtera seul.
        if let Some(join) = self.join.take()
            && join.is_finished()
        {
            let _ = join.join();
        }
        out
    }
}

/// Délai entre deux questions « faut-il abandonner ? ».
const STOP_CHECK: Duration = Duration::from_millis(100);

/// Serveur Hy-MT3 de toute l'appli.
static SERVER: OnDemand<Hosting> = OnDemand::new();

/// Serveur en service, dans son propre fil : lancé avec `--pdeathsig`, il
/// mourrait avec le fil du traducteur qui l'a lancé, même si d'autres s'en
/// servent encore.
struct Hosting {
    port: u16,
    /// Pourquoi le serveur s'est arrêté, s'il l'a fait.
    exit: Arc<Mutex<Option<String>>>,
    /// Lâché : le fil arrête le serveur.
    stop: Option<Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl Hosting {
    /// Le serveur en service, sinon un nouveau.
    fn get(gguf: PathBuf) -> Result<Arc<Held<Self>>, String> {
        SERVER.get(|h| h.exited().is_none(), || Self::launch(gguf))
    }

    fn launch(gguf: PathBuf) -> Result<Self, String> {
        let port = free_port()
            .ok_or_else(|| tr!("aucun port libre", "no free port", "没有空闲端口").to_owned())?;
        let (quit, stopped) = mpsc::channel::<()>();
        let (launched_tx, launched) = mpsc::channel();
        let exit = Arc::new(Mutex::new(None));
        let watched = exit.clone();
        let join = std::thread::Builder::new()
            .name("serveur-hy-mt3".into())
            .spawn(move || {
                let what = tr!("la traduction", "translation", "翻译");
                let started = local_server::launch("hy-mt3", VRAM_NEEDED_MIB, what, |device| {
                    mt::server_args(&gguf, port, device)
                });
                let (mut child, log) = match started {
                    Ok(started) => {
                        let _ = launched_tx.send(Ok(()));
                        started
                    }
                    Err(why) => {
                        let _ = launched_tx.send(Err(why));
                        return;
                    }
                };
                while let Err(RecvTimeoutError::Timeout) =
                    stopped.recv_timeout(Duration::from_millis(200))
                {
                    if let Ok(Some(status)) = child.try_wait() {
                        let why =
                            local_server::last_line(log.as_deref()).unwrap_or(status.to_string());
                        *watched.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
                        return;
                    }
                }
                stop(&mut child);
            })
            .map_err(|e| e.to_string())?;
        match launched.recv() {
            Ok(Ok(())) => Ok(Self {
                port,
                exit,
                stop: Some(quit),
                join: Some(join),
            }),
            failed => {
                let _ = join.join();
                Err(match failed {
                    Ok(Err(why)) => why,
                    _ => tr!(
                        "serveur perdu au lancement",
                        "server lost while starting",
                        "服务器在启动时丢失",
                    )
                    .into(),
                })
            }
        }
    }

    fn exited(&self) -> Option<String> {
        self.exit.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Hosting {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct Worker {
    target: &'static str,
    input: Receiver<SttEvent>,
    output: Sender<SttEvent>,
    streaming: Streaming,
    closed: bool,
    failure: Arc<OnceLock<String>>,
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
        failure: Arc<OnceLock<String>>,
    ) -> Self {
        Self {
            target,
            input,
            output,
            streaming: Streaming::new(),
            closed: false,
            failure,
        }
    }

    fn mark_untranslated(&self, why: &str) {
        // La première raison est gardée.
        let _ = self.failure.set(why.to_owned());
    }

    fn notice(&self, message: String) {
        let _ = self.output.send(SttEvent::Notice(message));
    }

    /// Reçoit ce qui est arrivé (au plus `wait` d'attente s'il n'y a rien).
    fn receive(&mut self, wait: Duration) {
        // Voie fermée : plus rien n'arrivera, mais l'attente reste due (le
        // serveur qui se charge est réinterrogé à ce rythme, pas en boucle).
        if self.closed {
            std::thread::sleep(wait);
            return;
        }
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
    fn pass_through(&mut self, why: &str) {
        self.mark_untranslated(why);
        while let Ok(event) = self.input.recv() {
            let _ = self.output.send(event);
        }
    }

    fn run(mut self, gguf: PathBuf) {
        let started = Instant::now();
        let hosting = match Hosting::get(gguf) {
            Ok(hosting) => hosting,
            Err(why) => {
                self.notice(tr!(
                    format!("traduction locale impossible ({why}) : sous-titres sans traduction"),
                    format!("local translation unavailable ({why}): subtitles without translation"),
                    format!("本机翻译不可用（{why}）：字幕不翻译"),
                ));
                return self.pass_through(&why);
            }
        };
        let server = Server::new(hosting.port);
        // Chargement : ce qui arrive attend dans la file.
        loop {
            if server.healthy() {
                break;
            }
            if let Some(why) = hosting.exited() {
                self.notice(tr!(
                    format!("traduction locale arrêtée ({why}) : sous-titres sans traduction"),
                    format!("local translation stopped ({why}): subtitles without translation"),
                    format!("本地翻译已停止（{why}）：字幕不翻译"),
                ));
                drop(hosting);
                return self.drain_untranslated(&why);
            }
            if started.elapsed() > READY_WAIT {
                self.notice(
                    tr!(
                        "traduction locale pas prête au bout de 2 min : sous-titres sans traduction",
                        "local translation not ready after 2 min: subtitles without translation",
                        "本地翻译 2 分钟后仍未就绪：字幕不翻译",
                    )
                    .into(),
                );
                drop(hosting);
                return self.drain_untranslated(tr!(
                    "pas prête au bout de 2 min",
                    "not ready after 2 min",
                    "2 分钟后仍未就绪",
                ));
            }
            self.receive(Duration::from_millis(200));
        }
        let took = i18n::seconds(started.elapsed().as_secs_f64(), 0);
        self.notice(tr!(
            format!("traduction locale prête (Hy-MT3, {took})"),
            format!("local translation ready (Hy-MT3, {took})"),
            format!("本地翻译已就绪（Hy-MT3，{took}）"),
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
                            self.notice(tr!(
                                format!("traduction locale : {why} ; phrase laissée telle quelle"),
                                format!("local translation: {why}; sentence left as is"),
                                format!("本地翻译：{why}；该句保留原文"),
                            ));
                        }
                        failing = true;
                        self.mark_untranslated(&why);
                        if hosting.exited().is_some() {
                            self.notice(
                                tr!(
                                    "serveur de traduction arrêté : sous-titres sans traduction",
                                    "translation server stopped: subtitles without translation",
                                    "翻译服务器已停止：字幕不翻译",
                                )
                                .into(),
                            );
                            drop(hosting);
                            return self.drain_untranslated(&why);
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
    }

    /// Serveur perdu : le texte en attente part tel quel, puis tout le reste.
    fn drain_untranslated(&mut self, why: &str) {
        self.mark_untranslated(why);
        while let Some(job) = self.streaming.next_job() {
            let text = job.text.clone();
            for event in self.streaming.done(&job, text) {
                let _ = self.output.send(event);
            }
        }
        if !self.closed {
            self.pass_through(why);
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
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            tr!("réponse illisible", "unreadable answer", "无法读取响应").to_owned()
        })?;
        let content = value["content"].as_str().ok_or(tr!(
            "réponse sans texte",
            "answer without text",
            "响应中没有文本",
        ))?;
        Ok(mt::completed(&job.prefix, content))
    }
}

fn no_target(target: &voxbridge_core::config::Lang) -> String {
    let code = target.as_str();
    tr!(
        format!("Hy-MT3 ne traduit pas vers « {code} »"),
        format!("Hy-MT3 doesn't translate into “{code}”"),
        format!("Hy-MT3 无法译成“{code}”"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::Lang;

    #[test]
    fn a_text_is_whole_only_when_every_piece_is_translated() {
        let texts = |texts: [&str; 2], failure: Option<&str>| Translations {
            texts: texts.map(|t| Some(t.to_owned())).to_vec(),
            failure: failure.map(str::to_owned),
        };
        let en = Lang::new("en");
        assert_eq!(
            texts(["Hello.", "Bye."], None).whole(&en),
            Ok("Hello. Bye.".into())
        );
        // Une phrase restée en français : rien n'est mélangé.
        assert_eq!(
            texts(["Hello.", "Salut."], Some("serveur arrêté")).whole(&en),
            Err("serveur arrêté".into())
        );
    }
}
