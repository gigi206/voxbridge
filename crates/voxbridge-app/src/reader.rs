//! Lecture à voix haute : texte découpé en morceaux, synthèse Gemini en flux,
//! lecture PipeWire. La synthèse va plus vite que la lecture : son audio
//! attend dans une file, que le thread d'alimentation verse dans le ring du
//! flux PipeWire au rythme de la lecture. Le morceau suivant n'est demandé
//! qu'une fois l'attente redescendue sous [`AHEAD`] (quota par minute, et rien
//! de gaspillé si la lecture est arrêtée).
//!
//! Niveau gratuit (choix de l'utilisateur) : 10 requêtes par jour et par
//! modèle. Les modèles sont essayés dans l'ordre ; un modèle épuisé est
//! mémorisé sur le disque jusqu'au retour annoncé par Google.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use voxbridge_audio_pw::SpeechStats;
use voxbridge_gemini::tts::{self, Pacer, QuotaPeriod, TTS_RATE, TtsError};

use crate::flows::SharedPw;

/// Ring du flux PipeWire : 10 s.
const RING_SECONDS: usize = 10;
/// Audio d'avance au-delà duquel le morceau suivant attend.
const AHEAD: Duration = Duration::from_secs(60);
/// Essais d'un morceau refusé pour quota.
const QUOTA_ATTEMPTS: u32 = 4;
/// Attente minimale après un refus pour quota.
const QUOTA_MIN_WAIT: Duration = Duration::from_secs(5);
/// Modèle épuisé sans délai annoncé : réessayé le lendemain (secondes).
const DAY_FALLBACK: u64 = 24 * 3600;

/// Modèles Gemini TTS essayés dans l'ordre (quotas gratuits séparés, même
/// bibliothèque de voix).
pub const GEMINI_TTS_MODELS: [&str; 2] = ["gemini-3.8-flash-lite-tts", "gemini-3.8-flash-tts"];

/// Rythme des requêtes TTS par modèle, commun à toutes les lectures du
/// processus (le quota est par minute glissante).
static PACERS: LazyLock<Mutex<BTreeMap<String, Pacer>>> = LazyLock::new(Mutex::default);

fn with_pacer<T>(model: &str, f: impl FnOnce(&mut Pacer) -> T) -> T {
    let mut pacers = PACERS.lock().unwrap_or_else(|e| e.into_inner());
    f(pacers.entry(model.to_owned()).or_default())
}

/// Fin du quota du jour des modèles épuisés (secondes Unix), gardée dans
/// `~/.local/state/voxbridge/gemini-tts-quota.state` (`modèle=fin`).
#[derive(Debug, Default, PartialEq)]
struct Exhausted(BTreeMap<String, u64>);

impl Exhausted {
    fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .filter_map(|l| l.split_once('='))
                .filter_map(|(m, t)| Some((m.trim().to_owned(), t.trim().parse().ok()?)))
                .collect(),
        )
    }

    fn format(&self) -> String {
        self.0.iter().map(|(m, t)| format!("{m}={t}\n")).collect()
    }

    /// Temps restant avant le retour de `model` (nul s'il est disponible).
    fn remaining(&self, model: &str, now: u64) -> Duration {
        Duration::from_secs(self.0.get(model).map_or(0, |&end| end.saturating_sub(now)))
    }

    fn mark(&mut self, model: &str, until: u64) {
        self.0.insert(model.to_owned(), until);
    }

    fn path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
        Some(base.join("voxbridge/gemini-tts-quota.state"))
    }

    fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map_or_else(Self::default, |t| Self::parse(&t))
    }

    fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("state.tmp");
        if std::fs::write(&tmp, self.format()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Nom court d'un modèle pour les messages.
fn model_label(model: &str) -> &str {
    match model {
        "gemini-3.8-flash-lite-tts" => "Gemini Flash-Lite",
        "gemini-3.8-flash-tts" => "Gemini Flash",
        other => other,
    }
}
const POLL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone)]
pub struct ReadSettings {
    /// Modèles essayés dans l'ordre quand le quota du jour est épuisé.
    pub models: Vec<String>,
    pub voice: String,
    /// `node.name` de la sortie (défaut : sortie par défaut).
    pub output: Option<String>,
    /// Taille maximale d'un morceau (caractères).
    pub chunk_chars: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReaderEvent {
    /// Synthèse du morceau `index` (à partir de 1) sur `total`.
    Chunk { index: usize, total: usize },
    /// Quota Gemini atteint : nouvel essai dans `seconds`.
    Waiting { seconds: u64 },
    /// Information (changement de modèle).
    Notice(String),
    /// Tout a été lu.
    Finished,
    /// Échec de la synthèse : ce qui a déjà été reçu est encore lu, puis
    /// [`ReaderEvent::Finished`] arrive.
    Failed(String),
}

pub struct ReaderHandle {
    cancel: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    pw: SharedPw,
    stats: Arc<SpeechStats>,
}

impl ReaderHandle {
    /// Trous dans la lecture (manque d'audio avant la fin du texte).
    pub fn underruns(&self) -> u64 {
        self.stats.underruns.load(Ordering::Relaxed)
    }

    /// Arrête la lecture : le son se coupe tout de suite. Les threads se
    /// terminent d'eux-mêmes sans être attendus (une requête en cours de
    /// connexion peut mettre jusqu'à son délai à rendre la main).
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = crate::flows::lock(&self.pw).stop_speech();
        self.threads.clear();
    }
}

impl Drop for ReaderHandle {
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            self.shutdown();
        }
    }
}

/// Lance la lecture de `text`. Les événements arrivent sur `events`, suivis
/// d'un appel à `notify` (rafraîchissement de l'interface).
pub fn start(
    pw: SharedPw,
    api_key: String,
    text: &str,
    settings: ReadSettings,
    events: mpsc::Sender<ReaderEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) -> Result<ReaderHandle> {
    let chunks = tts::split_text(text, settings.chunk_chars);
    anyhow::ensure!(!chunks.is_empty(), "rien à lire : le texte est vide");
    let (producer, consumer) = rtrb::RingBuffer::new(TTS_RATE as usize * RING_SECONDS);
    let input_done = Arc::new(AtomicBool::new(false));
    let stats = crate::flows::lock(&pw).start_speech(
        consumer,
        TTS_RATE,
        settings.output.as_deref(),
        input_done.clone(),
    )?;
    let speech_stats = stats.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    // Échantillons reçus mais pas encore versés dans le ring.
    let pending = Arc::new(AtomicUsize::new(0));
    let (blocks_tx, blocks_rx) = mpsc::channel::<Vec<f32>>();
    let send = {
        let (events, notify) = (events.clone(), notify.clone());
        move |event: ReaderEvent| {
            let _ = events.send(event);
            notify();
        }
    };
    let synth = {
        let (cancel, pending, stats, send) =
            (cancel.clone(), pending.clone(), stats.clone(), send.clone());
        std::thread::Builder::new()
            .name("lecture-synthese".into())
            .spawn(move || {
                let result = synthesize(
                    &api_key, &chunks, &settings, &cancel, &pending, &stats, &blocks_tx, &send,
                );
                if let Err(message) = result {
                    send(ReaderEvent::Failed(message));
                }
                // `blocks_tx` est relâché ici : l'alimentation sait que tout est reçu.
            })?
    };
    let feeder = {
        let cancel = cancel.clone();
        std::thread::Builder::new()
            .name("lecture-alimentation".into())
            .spawn(move || {
                if feed(producer, blocks_rx, &pending, &stats, &input_done, &cancel) {
                    send(ReaderEvent::Finished);
                }
            })?
    };
    Ok(ReaderHandle {
        cancel,
        threads: vec![synth, feeder],
        pw,
        stats: speech_stats,
    })
}

/// Audio d'avance (file + ring), en durée.
fn ahead(pending: &AtomicUsize, stats: &SpeechStats) -> Duration {
    let samples = pending.load(Ordering::Relaxed) + stats.queued.load(Ordering::Relaxed);
    Duration::from_secs_f64(samples as f64 / f64::from(TTS_RATE))
}

/// Attend `delay` ; faux si la lecture est annulée entre-temps.
fn wait(delay: Duration, cancel: &AtomicBool) -> bool {
    let end = Instant::now() + delay;
    while Instant::now() < end {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100).min(end - Instant::now()));
    }
    !cancel.load(Ordering::Relaxed)
}

#[allow(clippy::too_many_arguments)]
fn synthesize(
    api_key: &str,
    chunks: &[String],
    settings: &ReadSettings,
    cancel: &AtomicBool,
    pending: &AtomicUsize,
    stats: &SpeechStats,
    blocks: &mpsc::Sender<Vec<f32>>,
    send: &impl Fn(ReaderEvent),
) -> Result<(), String> {
    let mut exhausted = Exhausted::load();
    for (i, chunk) in chunks.iter().enumerate() {
        while ahead(pending, stats) > AHEAD {
            if !wait(Duration::from_millis(500), cancel) {
                return Ok(());
            }
        }
        send(ReaderEvent::Chunk {
            index: i + 1,
            total: chunks.len(),
        });
        let mut attempt = 1;
        loop {
            let now = unix_now();
            let Some(model) = settings
                .models
                .iter()
                .find(|m| exhausted.remaining(m, now).is_zero())
            else {
                let back = settings
                    .models
                    .iter()
                    .map(|m| exhausted.remaining(m, now))
                    .min()
                    .unwrap_or_default();
                return Err(format!(
                    "quota gratuit du jour épuisé pour Gemini TTS ; de nouveau disponible dans {}",
                    hours_minutes(back)
                ));
            };
            let delay = with_pacer(model, |p| p.delay(Instant::now()));
            if !delay.is_zero() {
                send(ReaderEvent::Waiting {
                    seconds: delay.as_secs_f64().ceil() as u64,
                });
                if !wait(delay, cancel) {
                    return Ok(());
                }
            }
            with_pacer(model, |p| p.record(Instant::now()));
            let result = tts::speak(api_key, model, &settings.voice, chunk, cancel, |samples| {
                pending.fetch_add(samples.len(), Ordering::Relaxed);
                let _ = blocks.send(samples.to_vec());
            });
            // Un refus pour quota arrive avant tout audio : relancer le
            // morceau (même modèle ou suivant) ne répète rien.
            match result {
                Ok(()) => break,
                Err(TtsError::Cancelled) => return Ok(()),
                // Quota du jour : modèle suivant, sans attendre.
                Err(TtsError::RateLimited {
                    retry_after,
                    quota: Some((_, QuotaPeriod::Day)),
                    ..
                }) => {
                    let until = retry_after.map_or(DAY_FALLBACK, |d| d.as_secs());
                    exhausted.mark(model, unix_now() + until);
                    exhausted.save();
                    send(ReaderEvent::Notice(format!(
                        "quota du jour de {} épuisé (retour dans {})",
                        model_label(model),
                        hours_minutes(Duration::from_secs(until))
                    )));
                }
                // Quota par minute : le régulateur apprend la limite et règle
                // l'attente ; le délai annoncé par le serveur sert de plancher.
                Err(TtsError::RateLimited {
                    retry_after,
                    message,
                    ..
                }) if attempt < QUOTA_ATTEMPTS => {
                    with_pacer(model, |p| p.learn(&message));
                    let floor = retry_after.unwrap_or_default().max(QUOTA_MIN_WAIT);
                    let delay = with_pacer(model, |p| p.delay(Instant::now())).max(floor);
                    send(ReaderEvent::Waiting {
                        seconds: delay.as_secs_f64().ceil() as u64,
                    });
                    if !wait(delay, cancel) {
                        return Ok(());
                    }
                    attempt += 1;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    Ok(())
}

/// « 10 h 39 min », « 25 min », « 40 s ».
fn hours_minutes(d: Duration) -> String {
    let secs = d.as_secs();
    match (secs / 3600, secs % 3600 / 60) {
        (0, 0) => format!("{secs} s"),
        (0, m) => format!("{m} min"),
        (h, m) => format!("{h} h {m:02} min"),
    }
}

/// Verse les blocs reçus dans le ring au rythme de la lecture. Vrai si tout
/// a été joué (fin normale), faux si la lecture a été annulée.
fn feed(
    mut producer: rtrb::Producer<f32>,
    blocks: mpsc::Receiver<Vec<f32>>,
    pending: &AtomicUsize,
    stats: &SpeechStats,
    input_done: &AtomicBool,
    cancel: &AtomicBool,
) -> bool {
    let mut current: Vec<f32> = Vec::new();
    let mut offset = 0;
    let mut received_all = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if offset == current.len() && !received_all {
            match blocks.recv_timeout(POLL) {
                Ok(block) => {
                    current = block;
                    offset = 0;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => received_all = true,
            }
        }
        if offset < current.len() {
            let n = producer.slots().min(current.len() - offset);
            if n > 0
                && let Ok(chunk) = producer.write_chunk_uninit(n)
            {
                let written = chunk.fill_from_iter(current[offset..offset + n].iter().copied());
                offset += written;
                pending.fetch_sub(written, Ordering::Relaxed);
            } else {
                std::thread::sleep(POLL);
            }
            continue;
        }
        if received_all {
            input_done.store(true, Ordering::Release);
            // Fin : le ring se vide (le callback publie son remplissage).
            if producer.slots() == producer.buffer().capacity()
                && stats.queued.load(Ordering::Relaxed) == 0
            {
                // Laisse sortir les derniers cycles déjà remis à PipeWire.
                std::thread::sleep(Duration::from_millis(300));
                return true;
            }
            std::thread::sleep(POLL);
        }
    }
}

// ------------------------------------------------------- ligne de commande

/// `voxbridge read` : lit le texte et rend la main à la fin (ou sur Ctrl+C).
pub fn run_cli(text: &str, settings: ReadSettings) -> Result<()> {
    let (api_key, _) = crate::secrets::gemini_api_key().ok_or_else(|| {
        anyhow::anyhow!("clé Gemini absente : variable d'environnement GEMINI_API_KEY ou interface")
    })?;
    let stop = crate::monitor::stop_flag()?;
    let pw: SharedPw = Arc::new(std::sync::Mutex::new(voxbridge_audio_pw::PwThread::spawn()?));
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    let handle = start(pw, api_key, text, settings, tx, Arc::new(|| {}))?;
    let mut failure = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            println!("[{:6.2} s] arrêt demandé", started.elapsed().as_secs_f32());
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => {
                println!(
                    "[{:6.2} s] {}",
                    started.elapsed().as_secs_f32(),
                    describe(&event)
                );
                match event {
                    ReaderEvent::Finished => break,
                    // Ce qui a déjà été reçu est encore lu : `Finished` suit.
                    ReaderEvent::Failed(message) => failure = Some(message),
                    _ => {}
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    println!("trous dans la lecture : {}", handle.underruns());
    handle.stop();
    match failure {
        Some(message) => anyhow::bail!(message),
        None => Ok(()),
    }
}

fn describe(event: &ReaderEvent) -> String {
    match event {
        ReaderEvent::Chunk { index, total } => format!("synthèse du morceau {index}/{total}"),
        ReaderEvent::Waiting { seconds } => {
            format!("quota Gemini atteint : nouvel essai dans {seconds} s")
        }
        ReaderEvent::Notice(message) => message.clone(),
        ReaderEvent::Finished => "lecture terminée".into(),
        ReaderEvent::Failed(message) => format!("échec : {message}"),
    }
}

/// `voxbridge voices` : voix Gemini en français.
pub fn list_voices_cli(languages: &[&str]) -> Result<()> {
    let (api_key, _) = crate::secrets::gemini_api_key().ok_or_else(|| {
        anyhow::anyhow!("clé Gemini absente : variable d'environnement GEMINI_API_KEY ou interface")
    })?;
    let voices = tts::list_voices(&api_key, languages)?;
    for v in &voices {
        println!("{:22} {:6} {:6} {}", v.id, v.gender, v.pitch, v.description);
    }
    println!("{} voix", voices.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_models_roundtrip_and_expire() {
        let mut e = Exhausted::default();
        e.mark("gemini-3.8-flash-lite-tts", 1_000);
        e.mark("gemini-3.8-flash-tts", 2_000);
        let back = Exhausted::parse(&e.format());
        assert_eq!(back, e);
        assert_eq!(
            back.remaining("gemini-3.8-flash-lite-tts", 400),
            Duration::from_secs(600)
        );
        assert_eq!(
            back.remaining("gemini-3.8-flash-lite-tts", 1_000),
            Duration::ZERO
        );
        assert_eq!(back.remaining("autre", 0), Duration::ZERO);
        // Lignes illisibles ignorées.
        assert_eq!(Exhausted::parse("x\ny=abc\n").0.len(), 0);
    }

    #[test]
    fn delays_read_naturally() {
        assert_eq!(hours_minutes(Duration::from_secs(40)), "40 s");
        assert_eq!(hours_minutes(Duration::from_secs(25 * 60 + 3)), "25 min");
        assert_eq!(
            hours_minutes(Duration::from_secs(10 * 3600 + 39 * 60 + 49)),
            "10 h 39 min"
        );
    }
}
