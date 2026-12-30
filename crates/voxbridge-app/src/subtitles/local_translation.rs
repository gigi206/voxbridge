//! Sous-titres traduits sur cette machine : Hy-MT3 servi par `llama-server`
//! et la traduction en direct de
//! [`voxbridge_core::local_translation::Streaming`] dans son propre fil. Un
//! seul serveur pour toute l'appli, quelle que soit la langue d'arrivée (elle
//! est dans la consigne) : lancé par le premier traducteur, arrêté avec le
//! dernier.
//! Le modèle se télécharge à la demande (version épinglée, SHA-256
//! vérifié) ; llama.cpp est celui de l'assistant.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use voxbridge_core::config::Lang;
use voxbridge_core::local_translation::{
    self as mt, GGUF_NAME, GGUF_SHA256, GGUF_SIZE, Job, Streaming, VRAM_NEEDED_MIB,
};
use voxbridge_core::stt::SttEvent;
use voxbridge_core::sync::LockExt as _;
use voxbridge_fetch::network_cause;

use crate::gpu;
use crate::guarded::crash_of;
use crate::i18n::{self, tr};
use crate::llama::{self, Loading, OwnGguf, Trial};
use crate::shared::{Held, OnDemand};

/// Modèle téléchargé par voxbridge.
pub const GGUF: OwnGguf = OwnGguf {
    folder: "hy-mt3",
    file: &[(GGUF_NAME, GGUF_SIZE, GGUF_SHA256)],
    url: mt::gguf_url,
};
/// Attente du serveur (chargement mesuré : 2 à 4 s).
const READY_WAIT: Duration = Duration::from_secs(120);
/// Serveur perdu après avoir servi au moins ce temps : relancé. Plus tôt, la
/// même cause l'arrêterait encore.
const RELAUNCH_AFTER: Duration = Duration::from_secs(60);
/// Une traduction ne dure jamais si longtemps (0,2 s mesurées).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Jetons d'une demande au plus, large pour un morceau ([`mt::PIECE_MAX`]) :
/// atteint, la réponse est coupée et n'est pas gardée.
const MAX_TOKENS: u32 = 512;

/// Après une demande ratée : le temps que l'arrêt du serveur, s'il en est la
/// cause, soit connu (il est regardé toutes les 200 ms).
const EXIT_KNOWN: Duration = Duration::from_millis(300);
/// Demandes ratées de suite, serveur en marche, avant de le croire perdu :
/// bloqué, chacune attend [`REQUEST_TIMEOUT`].
const MISSES: usize = 3;
/// Attente de la fin d'un serveur perdu avant d'en lancer un autre.
const GONE_WAIT: Duration = Duration::from_secs(5);
/// Phrases laissées telles quelles retenues au plus.
const LEFT_KEPT: usize = 256;
/// Attente des traductions d'un enregistrement ou d'un long texte :
/// chargement compris, et bien plus par phrase qu'elle n'en prend.
const LONG_WAIT: Duration = Duration::from_secs(600);
const LONG_PIECE_WAIT: Duration = Duration::from_secs(1);

/// Temps laissé à `pieces` phrases d'un long texte.
pub(crate) fn long_wait(pieces: usize) -> Duration {
    LONG_WAIT + LONG_PIECE_WAIT * u32::try_from(pieces).unwrap_or(u32::MAX)
}

/// Pourquoi une demande n'a pas donné de traduction.
#[derive(Debug, PartialEq)]
enum Miss {
    /// Réponse arrêtée par la limite : ce texte seulement.
    Cut,
    /// Le traducteur ne répond pas, ou mal.
    Down(String),
}

/// Demandes qui traduisent `job` : (texte, début imposé). Trop long pour une
/// réponse : phrase par phrase, sans le début imposé.
fn requests(job: &Job) -> Vec<(String, &str)> {
    if job.text.chars().count() <= mt::PIECE_MAX {
        vec![(job.text.clone(), job.prefix.as_str())]
    } else {
        mt::pieces(&job.text).into_iter().map(|p| (p, "")).collect()
    }
}

/// Suite du début imposé, lue dans la réponse du serveur.
fn continuation(body: &str) -> Result<String, Miss> {
    let unreadable = || Miss::Down(tr!("subtitles_local_translation.unreadable_answer").to_owned());
    let value: Value = serde_json::from_str(body).map_err(|_| unreadable())?;
    if value["stop_type"] == "limit" {
        return Err(Miss::Cut);
    }
    let content = value["content"].as_str();
    content
        .map(str::to_owned)
        .ok_or_else(|| Miss::Down(tr!("subtitles_local_translation.answer_without_text").into()))
}

/// Ce qui manque pour traduire en local vers `target` ; rien : possible.
pub fn missing(target: &voxbridge_core::config::Lang) -> Option<String> {
    missing_with(target, llama::usable_server_exists)
}

/// La même question posée à chaque image : sans attendre `llama-server`.
pub fn missing_now(target: &voxbridge_core::config::Lang) -> Option<String> {
    missing_with(target, llama::usable_server_now)
}

fn missing_with(
    target: &voxbridge_core::config::Lang,
    usable_server: fn() -> bool,
) -> Option<String> {
    if mt::target_name(target).is_none() {
        return Some(no_target(target));
    }
    if GGUF.path().is_none() {
        return Some(i18n::to_download(i18n::hy_mt3_model()));
    }
    // La carte d'abord : sans elle, « Télécharger » est grisé.
    if let Err(why) = gpu::card_fits_for(VRAM_NEEDED_MIB) {
        return Some(why);
    }
    if !usable_server() {
        return Some(tr!("subtitles_local_translation.llama_cpp_missing_or_without_nvidia").into());
    }
    None
}

/// Traducteur d'une voie : reçoit les événements de la reconnaissance
/// vocale, rend la traduction (et les autres événements tels quels).
pub struct LocalTranslator {
    input: Option<Sender<SttEvent>>,
    output: Receiver<SttEvent>,
    join: Option<JoinHandle<()>>,
    /// Pourquoi du texte d'origine est passé sans traduction (serveur absent
    /// ou en panne, réponse coupée), la première fois ; mis avant l'envoi de
    /// ce texte.
    failure: Arc<OnceLock<String>>,
    /// Plus rien ne sera traduit ; mis avant l'envoi du texte d'origine.
    gone: Arc<AtomicBool>,
    /// Phrases laissées telles quelles, en tout ou en partie ; mises de même.
    left: Arc<Mutex<BTreeSet<u64>>>,
    /// Phrases définitives données et pas encore rendues, par numéro.
    owed: Mutex<BTreeMap<u64, SttEvent>>,
    /// Dit au fil que plus personne n'attend (mis à l'abandon).
    abandoned: Arc<AtomicBool>,
}

impl Drop for LocalTranslator {
    fn drop(&mut self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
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
    /// Nom de `target` pour le modèle, et son fichier ; `Err` : ce qui
    /// empêche de traduire, su sans rien lancer.
    pub fn ready(target: &Lang) -> Result<(&'static str, PathBuf), String> {
        let name = mt::target_name(target).ok_or_else(|| no_target(target))?;
        let missing = || i18n::to_download(i18n::hy_mt3_model());
        Ok((name, GGUF.path().ok_or_else(missing)?))
    }

    /// Lance le fil de traduction vers `target`. Il prend le serveur de
    /// l'appli ([`Hosting::get`]), lancé au besoin et arrêté avec le dernier qui
    /// s'en sert.
    pub fn start(target: &voxbridge_core::config::Lang) -> Result<Self, String> {
        let (name, gguf) = Self::ready(target)?;
        let (input, rx) = mpsc::channel();
        let (tx, output) = mpsc::channel();
        let failure = Arc::new(OnceLock::new());
        let worker = Worker::new(name, target.clone(), rx, tx, failure.clone());
        let (gone, left) = (worker.gone.clone(), worker.left.clone());
        let abandoned = worker.abandoned.clone();
        let join = std::thread::Builder::new()
            .name("traduction-locale".into())
            .spawn(move || worker.run_guarded(|w| w.serve(gguf.clone())))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            input: Some(input),
            output,
            join: Some(join),
            failure,
            gone,
            left,
            owed: Mutex::default(),
            abandoned,
        })
    }

    /// Traduit ces textes et s'arrête là, au plus `wait` d'attente
    /// (chargement compris), sans plus attendre dès que `stop` le dit.
    /// `on_text` reçoit chacun dès qu'il est rendu, avec son rang.
    pub fn translate_all(
        self,
        texts: Vec<String>,
        wait: Duration,
        stop: impl Fn() -> bool,
        mut on_text: impl FnMut(usize, &str),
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
        let rendered = self.finish_with(wait, stop, |event| {
            if let SttEvent::Final { id, text, .. } = event {
                on_text(*id as usize, text);
            }
        });
        for event in rendered {
            if let SttEvent::Final { id, text, .. } = event
                && let Some(slot) = done.get_mut(id as usize)
            {
                *slot = Some(text);
            }
        }
        let failure = failure.get().cloned().or_else(|| {
            done.iter()
                .any(Option::is_none)
                .then(|| tr!("subtitles_local_translation.no_answer_in_time").to_owned())
        });
        Translations {
            texts: done,
            failure,
        }
    }

    pub fn feed(&self, events: Vec<SttEvent>) {
        if let Some(input) = &self.input {
            for event in events {
                if let SttEvent::Final { id, .. } = &event {
                    self.owed.locked().insert(*id, event.clone());
                }
                let _ = input.send(event);
            }
        }
    }

    /// Ne compte plus comme dues les phrases que rendent `events` : traduites
    /// (avec leur original) ou laissées telles quelles. Comparé au texte : la
    /// traduction d'une version réécrite depuis ne rend pas la nouvelle.
    fn settle(&self, events: &[SttEvent]) {
        let mut owed = self.owed.locked();
        for event in events {
            let (SttEvent::Original { id, text } | SttEvent::Final { id, text, .. }) = event else {
                continue;
            };
            if let Some(SttEvent::Final { text: given, .. }) = owed.get(id)
                && given.split_whitespace().eq(text.split_whitespace())
            {
                owed.remove(id);
            }
        }
    }

    /// Phrases jamais rendues (délai, abandon, fil arrêté) : telles
    /// qu'entendues, et la raison notée.
    fn give_back(&self) -> Vec<SttEvent> {
        let owed = std::mem::take(&mut *self.owed.locked());
        let mut out = Vec::new();
        for event in owed.into_values() {
            if let SttEvent::Final { text, .. } = &event
                && !text.trim().is_empty()
            {
                out.extend(event.untranslated());
            }
        }
        if !out.is_empty() {
            let why = tr!("subtitles_local_translation.no_answer_in_time");
            let _ = self.failure.set(why.to_owned());
        }
        out
    }

    /// Plus rien ne sera traduit : vrai avant que du texte d'origine n'arrive
    /// par [`Self::poll`] pour cette raison.
    pub fn gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }

    /// La phrase `id` est restée, en tout ou en partie, dans sa langue.
    pub fn left_as_is(&self, id: u64) -> bool {
        self.left.locked().contains(&id)
    }

    /// Phrases données et pas encore rendues.
    pub fn owed(&self) -> usize {
        self.owed.locked().len()
    }

    /// Pourquoi, lisible aussi après [`Self::finish`] ; vide : tout est
    /// traduit jusqu'ici.
    pub fn failure(&self) -> Arc<OnceLock<String>> {
        self.failure.clone()
    }

    /// Français et avis reçus depuis le dernier appel. Fil de traduction
    /// fini : ce qu'il devait, tel qu'entendu.
    pub fn poll(&self) -> Vec<SttEvent> {
        let mut out = Vec::new();
        let over = loop {
            match self.output.try_recv() {
                Ok(event) => out.push(event),
                Err(e) => break e == mpsc::TryRecvError::Disconnected,
            }
        };
        self.settle(&out);
        if over {
            out.extend(self.give_back());
        }
        out
    }

    /// Fin de la voie : traductions en attente faites (au plus `wait`), puis
    /// serveur arrêté. Toute phrase définitive donnée est rendue : traduite,
    /// sinon telle quelle.
    pub fn finish(self, wait: Duration) -> Vec<SttEvent> {
        self.finish_unless(wait, || false)
    }

    /// Comme [`Self::finish`], sans plus attendre dès que `stop` le dit.
    pub fn finish_unless(self, wait: Duration, stop: impl Fn() -> bool) -> Vec<SttEvent> {
        self.finish_with(wait, stop, |_| {})
    }

    /// Comme [`Self::finish_unless`] ; `each` voit chaque événement arriver.
    fn finish_with(
        mut self,
        wait: Duration,
        stop: impl Fn() -> bool,
        mut each: impl FnMut(&SttEvent),
    ) -> Vec<SttEvent> {
        self.input = None;
        let deadline = Instant::now() + wait;
        let mut out = Vec::new();
        while !stop() {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(left.min(STOP_CHECK)) {
                Ok(event) => {
                    each(&event);
                    out.push(event);
                }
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
        self.settle(&out);
        out.extend(self.give_back());
        out
    }

    /// Sans serveur : ce qui lui est donné arrive par `Receiver`, ce qu'on
    /// envoie par `Sender` est ce qu'il rend.
    #[cfg(test)]
    pub(crate) fn detached() -> (Self, Receiver<SttEvent>, Sender<SttEvent>) {
        let (input, given) = mpsc::channel();
        let (answer, output) = mpsc::channel();
        let translator = Self {
            input: Some(input),
            output,
            join: None,
            failure: Arc::default(),
            gone: Arc::default(),
            left: Arc::default(),
            owed: Mutex::default(),
            abandoned: Arc::default(),
        };
        (translator, given, answer)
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
    trial: Trial,
    port: u16,
    /// Le serveur lancé, et sa clé.
    pid: u32,
    key: String,
    /// Mémoire de la carte qui lui est promise tant qu'il se charge.
    loading: Mutex<Option<Loading>>,
    /// Prêt depuis, pour le premier qui l'a vu l'être.
    ready: Arc<OnceLock<Instant>>,
    /// Pourquoi le serveur s'est arrêté, s'il l'a fait.
    exit: Arc<Mutex<Option<String>>>,
    /// Lâché : le fil arrête le serveur.
    stop: Option<Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl Hosting {
    /// Le serveur en service, sinon un nouveau.
    fn get(gguf: PathBuf) -> Result<Arc<Held<Self>>, String> {
        SERVER.get(Self::serving, || Self::launch(gguf))
    }

    fn launch(gguf: PathBuf) -> Result<Self, String> {
        let port = free_port()
            .ok_or_else(|| tr!("subtitles_local_translation.no_free_port").to_owned())?;
        Self::host(port, move || {
            let what = tr!("subtitles_local_translation.translation");
            llama::launch("hy-mt3", VRAM_NEEDED_MIB, what, |device| {
                mt::server_args(&gguf, port, device)
            })
        })
    }

    /// Le serveur que `start` lance pour `port`, dans son fil.
    fn host(
        port: u16,
        start: impl FnOnce() -> Result<llama::Launched, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (quit, stopped) = mpsc::channel::<()>();
        let (launched_tx, launched) = mpsc::channel();
        let exit = Arc::new(Mutex::new(None));
        let ready = Arc::new(OnceLock::new());
        let (watched, served) = (exit.clone(), ready.clone());
        let join = std::thread::Builder::new()
            .name("serveur-hy-mt3".into())
            .spawn(move || {
                let (trial, mut child, log) = match start() {
                    Ok(server) => {
                        let id = server.child.id();
                        let trial = server.trial.clone();
                        let _ = launched_tx.send(Ok((trial, id, server.key, server.loading)));
                        (server.trial, server.child, server.log)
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
                        if served.get().is_none() {
                            trial.exited(status);
                        }
                        let why =
                            llama::last_log_line(log.as_deref()).unwrap_or(status.to_string());
                        *watched.locked() = Some(why);
                        return;
                    }
                }
                stop(&mut child);
            })
            .map_err(|e| e.to_string())?;
        match launched.recv() {
            Ok(Ok((trial, pid, key, loading))) => Ok(Self {
                trial,
                port,
                pid,
                key,
                loading: Mutex::new(Some(loading)),
                ready,
                exit,
                stop: Some(quit),
                join: Some(join),
            }),
            failed => {
                let _ = join.join();
                Err(match failed {
                    Ok(Err(why)) => why,
                    _ => tr!("subtitles_local_translation.server_lost_while_starting").into(),
                })
            }
        }
    }

    fn exited(&self) -> Option<String> {
        self.exit.locked().clone()
    }

    /// Depuis combien de temps il sert, tous traducteurs compris : un second,
    /// arrivé juste avant sa perte, a droit lui aussi à celui qui le relance.
    fn served(&self) -> Duration {
        self.ready.get().map_or(Duration::ZERO, Instant::elapsed)
    }

    /// En service ; sinon, attend qu'il ait rendu la carte au suivant, et ne
    /// lui en réserve plus : un second traducteur le tient peut-être encore.
    fn serving(&self) -> bool {
        if self.exited().is_none() {
            return true;
        }
        let ended = || self.join.as_ref().is_none_or(JoinHandle::is_finished);
        within(GONE_WAIT, || ended().then_some(()));
        self.loading.locked().take();
        false
    }

    /// Perdu pour l'un, perdu pour tous : tenu par un second traducteur, un
    /// serveur bloqué serait rendu à celui qui le relance.
    fn condemn(&self, why: &str) {
        self.exit.locked().get_or_insert_with(|| why.to_owned());
        if let Some(stop) = &self.stop {
            let _ = stop.send(());
        }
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

/// Service arrêté, bloqué, ou jamais prêt.
#[derive(Debug)]
struct Lost {
    why: String,
    /// Temps pendant lequel il a bien servi ([`Hosting::served`]).
    served: Duration,
    /// Il n'a jamais servi, et un autre `llama-server` prend sa place.
    another: bool,
}

impl Lost {
    /// Aucun autre ne le remplace.
    fn new(why: String, served: Duration) -> Self {
        Self {
            why,
            served,
            another: false,
        }
    }

    fn relaunches(&self) -> bool {
        self.another || self.served >= RELAUNCH_AFTER
    }
}

struct Worker {
    /// Langue d'arrivée : son nom anglais, puis son code.
    target: &'static str,
    to: Lang,
    input: Receiver<SttEvent>,
    output: Sender<SttEvent>,
    streaming: Streaming,
    closed: bool,
    failure: Arc<OnceLock<String>>,
    /// Voir [`LocalTranslator`].
    gone: Arc<AtomicBool>,
    left: Arc<Mutex<BTreeSet<u64>>>,
    /// Le traducteur est lâché : ce qui reste à traduire n'intéresse plus.
    abandoned: Arc<AtomicBool>,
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
        to: Lang,
        input: Receiver<SttEvent>,
        output: Sender<SttEvent>,
        failure: Arc<OnceLock<String>>,
    ) -> Self {
        Self {
            target,
            to,
            input,
            output,
            streaming: Streaming::new(),
            closed: false,
            failure,
            gone: Arc::default(),
            left: Arc::default(),
            abandoned: Arc::default(),
        }
    }

    fn abandoned(&self) -> bool {
        self.abandoned.load(Ordering::Relaxed)
    }

    fn mark_untranslated(&self, why: &str) {
        // La première raison est gardée.
        let _ = self.failure.set(why.to_owned());
    }

    /// `job` n'est pas traduit : ce qui reste tel quel est noté, puis envoyé ;
    /// vrai s'il y en a. D'une fin ouverte, rien ne l'est : elle sera
    /// redemandée.
    fn leave(&mut self, job: &Job, why: &str) -> bool {
        let events = self.streaming.failed(job);
        if events.is_empty() {
            return false;
        }
        self.mark_untranslated(why);
        self.render(events);
        true
    }

    /// Envoie ce qui est traduit. Une phrase finie dit si elle reste dans sa
    /// langue : une reprise peut l'avoir traduite.
    fn render(&mut self, events: Vec<SttEvent>) {
        for event in events {
            if let SttEvent::Final { id, .. } = &event {
                let mut left = self.left.locked();
                if self.streaming.left_as_is(*id) {
                    left.insert(*id);
                    if left.len() > LEFT_KEPT {
                        left.pop_first();
                    }
                } else {
                    left.remove(id);
                }
            }
            let _ = self.output.send(event);
        }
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
            let events = self.streaming.push(event);
            self.render(events);
        }
    }

    /// Sans traduction : tout passe tel quel jusqu'à la fin de la voie.
    fn pass_through(&mut self) {
        while let Ok(event) = self.input.recv() {
            for event in event.untranslated() {
                let _ = self.output.send(event);
            }
        }
    }

    /// Comme [`Self::run`] ; un plantage se dit, puis ferme la sortie.
    fn run_guarded(self, serve: impl FnMut(&mut Self) -> Option<Lost>) {
        let (output, failure, gone) =
            (self.output.clone(), self.failure.clone(), self.gone.clone());
        if let Some(why) = crash_of(|| self.run(serve)) {
            gone.store(true, Ordering::Relaxed);
            let _ = output.send(SttEvent::Notice(tr!(
                "subtitles_local_translation.local_translation_stopped_subtitles_without"
            )));
            let _ = failure.set(why);
        }
    }

    /// Traduit jusqu'à la fin de la voie. Un serveur perdu après avoir bien
    /// servi, ou qu'un autre remplace, est relancé (`serve`) ; sinon le reste
    /// passe sans traduction.
    fn run(mut self, mut serve: impl FnMut(&mut Self) -> Option<Lost>) {
        while let Some(lost) = serve(&mut self) {
            // Rien n'a été demandé à celui-ci : tout attend le suivant.
            if lost.another {
                self.relaunching(&lost.why);
                continue;
            }
            // Le texte en attente part tel quel.
            while let Some(job) = self.streaming.next_job() {
                self.leave(&job, &lost.why);
            }
            if self.closed {
                return;
            }
            if !lost.relaunches() {
                self.mark_untranslated(&lost.why);
                self.gone.store(true, Ordering::Relaxed);
                return self.pass_through();
            }
            self.relaunching(&lost.why);
        }
    }

    fn relaunching(&self, why: &str) {
        self.notice(tr!(
            "subtitles_local_translation.local_translation_stopped_relaunching"
        ));
    }

    /// Un serveur, de son chargement à la fin de la voie ; `Some` : il
    /// manque, ou s'est arrêté.
    fn serve(&mut self, gguf: PathBuf) -> Option<Lost> {
        let started = Instant::now();
        let hosting = match Hosting::get(gguf) {
            Ok(hosting) => hosting,
            Err(why) => {
                self.notice(tr!(
                    "subtitles_local_translation.local_translation_unavailable_subtitles_without"
                ));
                return Some(Lost::new(why, Duration::ZERO));
            }
        };
        let server = Server::new(&hosting);
        // Chargement : ce qui arrive attend dans la file.
        loop {
            if self.abandoned() || (self.closed && self.streaming.idle()) {
                return None;
            }
            if server.healthy() {
                break;
            }
            if let Some(why) = hosting.exited() {
                let lost = Lost {
                    another: hosting.trial.has_successor(),
                    ..Lost::new(why, hosting.served())
                };
                if !lost.relaunches() {
                    let why = &lost.why;
                    self.notice(tr!(
                        "subtitles_local_translation.local_translation_stopped_subtitles_without"
                    ));
                }
                return Some(lost);
            }
            if started.elapsed() > READY_WAIT {
                // Il a pu bien servir un autre avant de se bloquer.
                let served = hosting.served();
                if served < RELAUNCH_AFTER {
                    self.notice(
                        tr!("subtitles_local_translation.local_translation_not_ready_after_2")
                            .into(),
                    );
                }
                let why = tr!("subtitles_local_translation.not_ready_after_2_min").to_owned();
                hosting.condemn(&why);
                return Some(Lost::new(why, served));
            }
            self.receive(Duration::from_millis(200));
        }
        let took = i18n::seconds(started.elapsed().as_secs_f64(), 0);
        self.notice(tr!(
            "subtitles_local_translation.local_translation_ready_hy_mt3"
        ));
        hosting.loading.locked().take();
        hosting.ready.get_or_init(Instant::now);
        hosting.trial.judged(true);
        let before = hosting.served();
        let mut lost = self.translate(
            |target, to, job| server.translate(target, to, job),
            || hosting.exited(),
        )?;
        lost.served += before;
        hosting.condemn(&lost.why);
        if lost.served < RELAUNCH_AFTER {
            self.notice(
                tr!("subtitles_local_translation.translation_server_stopped_subtitles_without")
                    .into(),
            );
        }
        Some(lost)
    }

    /// Traduit ce qui arrive jusqu'à la fin de la voie, ou jusqu'à ce que plus
    /// personne n'attende. `Some` : le serveur s'est arrêté (`stopped` le
    /// dit, même entre deux phrases) ou ne répond plus.
    fn translate(
        &mut self,
        mut ask: impl FnMut(&'static str, &Lang, &Job) -> Result<String, Miss>,
        stopped: impl Fn() -> Option<String>,
    ) -> Option<Lost> {
        let ready = Instant::now();
        let mut failing = false;
        // Demandes ratées de suite, et quand la première est partie.
        let (mut misses, mut since) = (0, ready);
        let lost = |why, until: Instant| {
            let served = until.duration_since(ready);
            Some(Lost::new(why, served))
        };
        while !self.abandoned() {
            if let Some(why) = stopped() {
                return lost(why, Instant::now());
            }
            let Some(job) = self.streaming.next_job() else {
                if self.closed {
                    break;
                }
                self.receive(Duration::from_millis(50));
                continue;
            };
            if misses == 0 {
                since = Instant::now();
            }
            match ask(self.target, &self.to, &job) {
                Ok(translated) => {
                    (failing, misses) = (false, 0);
                    let events = self.streaming.done(&job, translated);
                    self.render(events);
                }
                Err(miss) => {
                    let why = match miss {
                        // Ce texte seulement : le traducteur marche.
                        Miss::Cut => {
                            misses = 0;
                            tr!("overlay.incomplete_answer_cut_off").into()
                        }
                        Miss::Down(why) => {
                            misses += 1;
                            let cause = within(EXIT_KNOWN, &stopped);
                            if cause.is_some() || misses == MISSES {
                                let why = cause.unwrap_or(why);
                                self.leave(&job, &why);
                                return lost(why, since);
                            }
                            why
                        }
                    };
                    if self.leave(&job, &why) {
                        if !failing {
                            self.notice(tr!(
                                "subtitles_local_translation.local_translation_sentence_left_as_is"
                            ));
                        }
                        failing = true;
                    }
                }
            }
            // Ce qui est arrivé pendant la traduction, sans attendre.
            self.receive(Duration::ZERO);
        }
        None
    }
}

/// Ce que `ask` finit par dire, en attendant au plus `wait`.
fn within<T>(wait: Duration, ask: impl Fn() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + wait;
    loop {
        let found = ask();
        if found.is_some() || Instant::now() >= deadline {
            return found;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

struct Server {
    agent: ureq::Agent,
    base: String,
    port: u16,
    pid: u32,
    key: String,
}

impl Server {
    fn new(hosting: &Hosting) -> Self {
        let port = hosting.port;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            // Sur cette machine : jamais par le proxy de l'environnement.
            .proxy(None)
            .build()
            .into();
        Self {
            agent,
            base: format!("http://127.0.0.1:{port}"),
            port,
            pid: hosting.pid,
            key: hosting.key.clone(),
        }
    }

    /// Le port est tenu par le serveur lancé, et pas par un autre programme.
    fn ours(&self) -> bool {
        llama::port::listens(self.pid, self.port)
    }

    fn healthy(&self) -> bool {
        if !self.ours() {
            return false;
        }
        self.agent
            .get(&format!("{}/health", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(1)))
            .build()
            .call()
            .is_ok_and(|r| r.status() == 200)
    }

    /// Traduction de `job`, début imposé compris, dans la langue `to`
    /// (`target` : son nom anglais).
    fn translate(&self, target: &str, to: &Lang, job: &Job) -> Result<String, Miss> {
        let mut out = String::new();
        for (text, prefix) in requests(job) {
            if !text.is_empty() {
                let next = self.complete(target, &text, prefix)?;
                mt::append(&mut out, &next, to);
            }
        }
        Ok(out)
    }

    /// Une demande, gloutonne (les mots doivent se répéter d'une fois sur
    /// l'autre).
    fn complete(&self, target: &str, text: &str, prefix: &str) -> Result<String, Miss> {
        let body = json!({
            "prompt": mt::prompt(target, text, prefix),
            "temperature": 0,
            "top_k": 1,
            "n_predict": MAX_TOKENS,
            "cache_prompt": true,
        });
        if !self.ours() {
            let port = self.port;
            return Err(Miss::Down(tr!(
                "assistant_triage.something_else_listens_on_port"
            )));
        }
        let down = |e: ureq::Error| Miss::Down(network_cause(&e));
        let response = self
            .agent
            .post(&format!("{}/completion", self.base))
            .header("authorization", format!("Bearer {}", self.key))
            .header("content-type", "application/json")
            .send(body.to_string())
            .map_err(down)?;
        let status = response.status().as_u16();
        let answer = response.into_body().read_to_string().map_err(down)?;
        if status != 200 {
            return Err(Miss::Down(format!("HTTP {status}")));
        }
        Ok(mt::completed(prefix, &continuation(&answer)?))
    }
}

fn no_target(target: &voxbridge_core::config::Lang) -> String {
    let code = target.as_str();
    tr!("subtitles_local_translation.hy_mt3_doesnt_translate_into")
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::Lang;
    use voxbridge_core::local_translation::JobKind;

    fn fin(id: u64, text: &str) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(1.0),
            end: Some(2.0),
            provisional: false,
        }
    }

    fn original(id: u64, text: &str) -> SttEvent {
        SttEvent::Original {
            id,
            text: text.into(),
        }
    }

    /// « Arrêter » un long texte : ce qui attend n'est plus traduit.
    #[test]
    fn an_abandoned_translator_stops_at_the_sentence_in_hand() {
        let (input, mut worker, _output) = worker();
        for id in 0..3 {
            input.send(fin(id, "Some words to translate.")).unwrap();
        }
        drop(input);
        worker.receive(Duration::ZERO);
        let abandoned = worker.abandoned.clone();
        let mut asked = 0;
        let lost = worker.translate(
            |_, _, _| {
                asked += 1;
                abandoned.store(true, Ordering::Relaxed);
                Ok("Des mots.".into())
            },
            || None,
        );
        assert!(asked == 1 && lost.is_none());
    }

    /// Un traducteur qui plante le dit, et rend ce qu'il devait tel
    /// qu'entendu, comme ce qui vient après.
    #[test]
    fn a_crashed_translator_gives_the_sentences_back() {
        let (mut translator, _given, _answer) = LocalTranslator::detached();
        let (input, worker, output) = worker();
        translator.input = Some(input);
        translator.output = output;
        translator.failure = worker.failure.clone();
        translator.gone = worker.gone.clone();
        translator.feed(vec![fin(1, "Hello.")]);
        std::thread::spawn(|| worker.run_guarded(|_| panic!("essai")))
            .join()
            .unwrap();
        assert!(translator.gone());
        let told = translator.poll();
        assert!(matches!(&told[0], SttEvent::Notice(_)), "{told:?}");
        assert_eq!(told[1..], fin(1, "Hello.").untranslated()[..]);
        let why = translator.failure().get().cloned();
        assert_eq!(why.as_deref(), Some(i18n::stopped_unexpectedly()));
        translator.feed(vec![fin(2, "Goodbye.")]);
        assert_eq!(translator.poll(), fin(2, "Goodbye.").untranslated());
    }

    fn worker() -> (Sender<SttEvent>, Worker, Receiver<SttEvent>) {
        let (input, rx) = mpsc::channel();
        let (tx, output) = mpsc::channel();
        let to = Lang::new("fr");
        let worker = Worker::new("French", to, rx, tx, Arc::default());
        (input, worker, output)
    }

    /// Le serveur s'arrête sur une phrase finie : elle est rendue tout de
    /// suite, telle quelle.
    #[test]
    fn the_sentence_in_hand_survives_a_lost_server() {
        let (input, mut worker, output) = worker();
        input.send(fin(0, "Yes, of course.")).unwrap();
        worker.receive(Duration::ZERO);
        // L'arrêt n'est connu qu'un peu après la demande ratée : c'est lui, la
        // cause.
        let looked = std::cell::Cell::new(0);
        let lost = worker.translate(
            |_, _, _| Err(Miss::Down("port muet".into())),
            || {
                looked.set(looked.get() + 1);
                (looked.get() > 3).then(|| "tué".to_owned())
            },
        );
        assert_eq!(lost.unwrap().why, "tué");
        let given: Vec<SttEvent> = output.try_iter().collect();
        assert!(given.contains(&fin(0, "Yes, of course.")), "{given:?}");
        assert!(given.contains(&original(0, "Yes, of course.")));
    }

    /// Arrêté entre deux phrases : su tout de suite, sans rien demander.
    #[test]
    fn a_server_lost_in_the_silence_is_noticed_at_once() {
        let (_input, mut worker, output) = worker();
        let lost = worker.translate(
            |_, _, _| panic!("rien à traduire"),
            || Some("tué".to_owned()),
        );
        assert_eq!(lost.unwrap().why, "tué");
        assert_eq!(output.try_iter().count(), 0);
    }

    /// Une demande ratée ne condamne que sa phrase ; celle d'une phrase encore
    /// dite ne laisse rien tel quel.
    #[test]
    fn a_missed_request_costs_one_sentence_at_most() {
        let (input, mut worker, output) = worker();
        let open = SttEvent::Partial {
            id: 0,
            text: "Yes, of course we can do that".into(),
        };
        let mut asked = Vec::new();
        let mut ask = |worker: &mut Worker| {
            worker.receive(Duration::ZERO);
            worker.closed = true;
            worker.translate(
                |_, _, job| {
                    asked.push(job.kind);
                    match job.segment {
                        0 => Err(Miss::Down("trop lent".into())),
                        _ => Ok("Au revoir.".into()),
                    }
                },
                || None,
            )
        };
        input.send(open).unwrap();
        assert!(ask(&mut worker).is_none());
        assert!(!output.try_iter().any(|e| matches!(e, SttEvent::Notice(_))));
        assert!(worker.left.locked().is_empty() && worker.failure.get().is_none());
        for (id, text) in [(0, "Yes, of course."), (1, "Goodbye.")] {
            worker.closed = false;
            input.send(fin(id, text)).unwrap();
            assert!(ask(&mut worker).is_none());
        }
        let given: Vec<SttEvent> = output.try_iter().collect();
        assert!(given.contains(&fin(0, "Yes, of course.")), "{given:?}");
        assert!(given.contains(&fin(1, "Au revoir.")), "{given:?}");
        assert_eq!(*worker.left.locked(), BTreeSet::from([0]));
        assert!(!worker.gone.load(Ordering::Relaxed));
        assert_eq!(asked, [JobKind::Tail, JobKind::Final, JobKind::Final]);
    }

    /// Un serveur en marche qui rate tout est perdu, le temps des ratés non
    /// compté comme servi ; chaque phrase donnée revient.
    #[test]
    fn a_server_that_answers_nothing_is_lost_after_a_few_misses() {
        let (input, mut worker, output) = worker();
        for id in 0..6 {
            input.send(fin(id, "Some words to translate.")).unwrap();
        }
        worker.receive(Duration::ZERO);
        let start = Instant::now();
        let mut asked = 0;
        let lost = worker.translate(
            |_, _, _| {
                asked += 1;
                match asked {
                    // Une réponse entre deux : il marche.
                    3 => Ok("Des mots.".into()),
                    _ => Err(Miss::Down("sans réponse".into())),
                }
            },
            || None,
        );
        let lost = lost.expect("perdu");
        assert_eq!(asked, 3 + MISSES);
        assert_eq!(lost.why, "sans réponse");
        // Chaque ratée attend de savoir si le serveur s'est arrêté.
        assert!(lost.served + EXIT_KNOWN * 3 <= start.elapsed());
        let sentences = |e: &SttEvent| matches!(e, SttEvent::Final { .. });
        assert_eq!(output.try_iter().filter(sentences).count(), asked);
    }

    #[test]
    fn a_long_text_is_given_time_for_each_sentence() {
        assert_eq!(long_wait(0), LONG_WAIT);
        assert!(long_wait(5000) > Duration::from_secs(5000));
    }

    /// Un serveur perdu après avoir bien servi est relancé, pas un serveur
    /// qui tombe aussitôt ; ce qui suit passe alors avec son original.
    #[test]
    fn a_server_that_served_is_relaunched_once_it_is_lost() {
        let (input, worker, output) = worker();
        input.send(fin(0, "Deux.")).unwrap();
        drop(input);
        let mut served = vec![Duration::ZERO, RELAUNCH_AFTER];
        let mut launched = 0;
        worker.run(|_| {
            launched += 1;
            Some(Lost::new("arrêté".into(), served.pop()?))
        });
        assert_eq!(launched, 2);
        assert_eq!(given(&output), fin(0, "Deux.").untranslated());
    }

    /// Celui qui n'a jamais servi laisse sa place : le suivant traduit ce qui
    /// l'attendait, même une fois tout reçu.
    #[test]
    fn the_next_server_translates_what_was_waiting() {
        let (input, worker, output) = worker();
        input.send(fin(0, "Deux.")).unwrap();
        drop(input);
        let mut launched = 0;
        worker.run(|w| {
            launched += 1;
            if launched == 1 {
                w.receive(Duration::from_millis(1));
                w.receive(Duration::from_millis(1));
                assert!(w.closed);
                return Some(Lost {
                    another: true,
                    ..Lost::new("trop ancien".into(), Duration::ZERO)
                });
            }
            w.translate(|_, _, _| Ok("Two.".into()), || None)
        });
        assert_eq!(launched, 2);
        let given = given(&output);
        assert!(given.contains(&fin(0, "Two.")) && !given.contains(&fin(0, "Deux.")));
    }

    fn given(output: &Receiver<SttEvent>) -> Vec<SttEvent> {
        output
            .try_iter()
            .filter(|e| !matches!(e, SttEvent::Notice(_)))
            .collect()
    }

    /// Un serveur bloqué que deux traducteurs tiennent : perdu pour l'un, il
    /// s'arrête, l'autre le sait, et le suivant en a un nouveau.
    #[test]
    fn a_stuck_server_is_not_given_again() {
        let shared = OnDemand::<Hosting>::new();
        let get = || {
            let start = || {
                let child = std::process::Command::new("sleep").arg("60").spawn();
                Ok(llama::Launched {
                    trial: Trial::new("hy-mt3", "sleep".into()),
                    child: child.map_err(|e| e.to_string())?,
                    log: None,
                    key: String::new(),
                    loading: Loading::for_test(),
                })
            };
            shared
                .get(Hosting::serving, || Hosting::host(1, start))
                .unwrap()
        };
        let (first, second) = (get(), get());
        assert_eq!(first.pid, second.pid);
        // Prêt depuis longtemps pour l'un, il l'est pour l'autre.
        assert_eq!(second.served(), Duration::ZERO);
        first.ready.set(Instant::now() - RELAUNCH_AFTER).unwrap();
        assert!(second.served() >= RELAUNCH_AFTER);
        first.condemn("bloqué");
        assert_eq!(second.exited().as_deref(), Some("bloqué"));
        let third = get();
        assert_ne!(third.pid, first.pid);
        let running = |pid: u32| std::path::Path::new(&format!("/proc/{pid}")).exists();
        assert!(!running(first.pid) && running(third.pid));
        assert_eq!(third.exited(), None);
    }

    /// Un serveur qui sort en erreur sans avoir servi est mis de côté avant
    /// que son arrêt se sache ; après avoir servi, il ne l'est pas.
    #[test]
    fn a_server_that_never_served_is_put_aside() {
        let file = std::env::temp_dir().join(format!("voxbridge-hôte-{}", std::process::id()));
        std::fs::write(&file, "").unwrap();
        for has_served in [true, false] {
            let trial = Trial::new("essai-hôte", file.clone());
            let launched = trial.clone();
            let loading = Loading::for_test();
            let held = loading.held();
            let start = move || {
                let child = std::process::Command::new("sh")
                    .args(["-c", "sleep 0.3; exit 1"])
                    .spawn();
                Ok(llama::Launched {
                    trial: launched,
                    child: child.map_err(|e| e.to_string())?,
                    log: None,
                    key: String::new(),
                    loading,
                })
            };
            let hosting = Hosting::host(1, start).unwrap();
            if has_served {
                hosting.ready.set(Instant::now()).unwrap();
            }
            let started = Instant::now();
            while hosting.exited().is_none() {
                assert!(started.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(trial.is_aside(), !has_served);
            // Mort en se chargeant, encore tenu : sa mémoire est au suivant.
            assert!(held() && !hosting.serving() && !held());
        }
        std::fs::remove_file(file).unwrap();
    }

    /// Traducteur muet, en retard ou mort : chaque phrase donnée revient.
    #[test]
    fn a_sentence_never_translated_is_given_back_as_heard() {
        let (translator, _given, answer) = LocalTranslator::detached();
        translator.feed(vec![fin(0, "un"), fin(1, "deux"), fin(2, "vieux")]);
        // Réécrite pendant que sa première version se traduisait.
        translator.feed(vec![fin(2, "neuf")]);
        for event in [
            fin(1, "two"),
            original(1, "deux"),
            fin(2, "old"),
            original(2, "vieux"),
        ] {
            answer.send(event).unwrap();
        }
        assert_eq!(translator.poll().len(), 4);
        let failure = translator.failure();
        assert_eq!(
            translator.finish(Duration::from_millis(50)),
            [fin(0, "un"), fin(2, "neuf")]
                .map(SttEvent::untranslated)
                .concat()
        );
        assert!(failure.get().is_some());
    }

    /// Tout rendu : rien à redire, aucune panne notée.
    #[test]
    fn nothing_is_given_back_once_everything_is_rendered() {
        let (translator, _given, answer) = LocalTranslator::detached();
        translator.feed(vec![fin(0, "un  mot"), fin(1, "")]);
        // Laissée telle quelle, puis traduite (texte d'origine normalisé).
        answer.send(fin(1, "")).unwrap();
        answer.send(fin(0, "one word")).unwrap();
        answer.send(original(0, "un mot")).unwrap();
        let failure = translator.failure();
        assert_eq!(translator.finish(Duration::from_millis(50)).len(), 3);
        assert_eq!(failure.get(), None);
    }

    #[test]
    fn a_long_text_is_asked_sentence_by_sentence() {
        let job = |text: String, prefix: &str| Job {
            segment: 0,
            kind: JobKind::Final,
            text,
            prefix: prefix.into(),
        };
        let short = job("Deux. Phrases.".into(), "Two.");
        assert_eq!(requests(&short), [("Deux. Phrases.".to_owned(), "Two.")]);
        let long = job("Une phrase de la réunion. ".repeat(30), "A");
        let asked = requests(&long);
        assert_eq!(asked.len(), 30);
        assert!(
            asked
                .iter()
                .all(|(t, p)| p.is_empty() && t.chars().count() <= mt::PIECE_MAX)
        );
    }

    /// Réponse arrêtée par la limite de jetons : jamais prise pour une
    /// traduction entière.
    #[test]
    fn an_answer_cut_by_the_limit_is_not_a_translation() {
        let body = r#"{"content": " après-midi.", "stop_type": "eos"}"#;
        assert_eq!(continuation(body), Ok(" après-midi.".into()));
        let body = r#"{"content": "La réunion", "stop_type": "limit"}"#;
        assert_eq!(continuation(body), Err(Miss::Cut));
        assert!(matches!(continuation("<html>"), Err(Miss::Down(_))));
    }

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
