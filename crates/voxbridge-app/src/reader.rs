//! Lecture à voix haute : texte découpé en morceaux, synthèse (Gemini en flux,
//! ou voix locale au fil de l'eau), lecture PipeWire. La synthèse va
//! plus vite que la lecture : son audio attend dans une file, que le thread
//! d'alimentation verse dans le ring du flux PipeWire au rythme de la lecture.
//! Le morceau suivant n'est demandé qu'une fois l'attente redescendue sous
//! [`AHEAD`] (quota par minute, et rien de gaspillé si la lecture est arrêtée).
//!
//! Les voix de la chaîne de la lecture lisent dans l'ordre : la première,
//! puis ses relais, chacun prenant la main quand le précédent ne peut plus
//! lire (et la gardant jusqu'au bout). Gemini, niveau gratuit (choix de
//! l'utilisateur) : 10 requêtes par jour et par modèle ; un modèle épuisé
//! est mémorisé sur le disque jusqu'au retour annoncé par Google. Le flux
//! PipeWire suit la fréquence de chaque moteur (Gemini et Pocket 24 kHz,
//! siwis 22,05 kHz) : il est rouvert quand elle change.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use voxbridge_audio_pw::{AudioError, SpeechStats};
use voxbridge_core::catalog::{self, Activity, Chain, EngineId, GeminiFamily, Pick, Place, Slot};
use voxbridge_core::config::{AppConfig, Lang, LocalVoice, ServiceConfig};
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::words::{self, Word};
use voxbridge_gemini::models;
use voxbridge_gemini::quota::{Pacer, Quota, QuotaPeriod};
use voxbridge_gemini::tts::{self, TTS_RATE, TtsError};

use crate::flows::SharedPw;
use crate::guarded::guarded;
use crate::i18n::tr;
use crate::local_voice::{self, Speaker, Voice};
use crate::secrets;
use crate::services::audio::AudioService;

/// Ring du flux PipeWire : 10 s.
const RING_SECONDS: usize = 10;
/// Audio d'avance au-delà duquel la demande suivante attend.
const AHEAD: Duration = Duration::from_secs(60);
/// Essais d'un morceau refusé pour quota.
const QUOTA_ATTEMPTS: u32 = 4;
/// Attente minimale après un refus pour quota.
const QUOTA_MIN_WAIT: Duration = Duration::from_secs(5);
/// Modèle épuisé sans délai annoncé : réessayé le lendemain.
const DAY_FALLBACK: Duration = Duration::from_secs(24 * 3600);
/// Un quota par minute se libère en une minute : un délai plus long, marge
/// comprise, est celui d'un autre, même si le refus ne dit pas lequel.
const LONGEST_MINUTE: Duration = Duration::from_secs(120);

/// Temps pendant lequel ce refus écarte le modèle ; aucun : un quota par
/// minute, qui s'attend.
fn exhausted_for(quota: Option<Quota>, retry_after: Option<Duration>) -> Option<Duration> {
    let day = matches!(quota, Some((_, QuotaPeriod::Day)));
    let long = retry_after.is_some_and(|delay| delay > LONGEST_MINUTE);
    (day || long).then(|| retry_after.unwrap_or(DAY_FALLBACK))
}

/// Rythme des requêtes TTS par modèle, commun à toutes les lectures du
/// processus (le quota est par minute glissante).
static PACERS: LazyLock<Mutex<BTreeMap<String, Pacer>>> = LazyLock::new(Mutex::default);

fn with_pacer<T>(model: &str, f: impl FnOnce(&mut Pacer) -> T) -> T {
    let mut pacers = PACERS.locked();
    f(pacers.entry(model.to_owned()).or_default())
}

/// Combien de fois la clé Gemini a changé depuis le lancement.
static KEY_CHANGES: AtomicU64 = AtomicU64::new(0);

/// Fin du quota des modèles épuisés ([`exhausted_for`] ; secondes Unix),
/// gardée dans `~/.local/state/voxbridge/gemini-tts-quota.state`
/// (`modèle=fin`).
#[derive(Debug, Default, PartialEq)]
struct Exhausted {
    until: BTreeMap<String, u64>,
    /// La clé de ces quotas ([`KEY_CHANGES`]).
    key: u64,
}

impl Exhausted {
    fn parse(text: &str) -> Self {
        let until = text
            .lines()
            .filter_map(|l| l.split_once('='))
            .filter_map(|(m, t)| Some((m.trim().to_owned(), t.trim().parse().ok()?)))
            .collect();
        Self { until, key: 0 }
    }

    fn format(&self) -> String {
        self.until
            .iter()
            .map(|(m, t)| format!("{m}={t}\n"))
            .collect()
    }

    /// Temps restant avant le retour de `model` (nul s'il est disponible).
    fn remaining(&self, model: &str, now: u64) -> Duration {
        let end = self.until.get(model).copied().unwrap_or(0);
        Duration::from_secs(end.saturating_sub(now))
    }

    fn mark(&mut self, model: &str, until: u64) {
        self.until.insert(model.to_owned(), until);
    }

    fn path() -> Option<PathBuf> {
        voxbridge_paths::state_file("gemini-tts-quota.state")
    }

    fn load() -> Self {
        // Lu avant le fichier : effacé entre les deux, il ne reviendra pas.
        let key = KEY_CHANGES.load(Ordering::Relaxed);
        let kept = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map_or_else(Self::default, |t| Self::parse(&t));
        Self { key, ..kept }
    }

    /// La clé Gemini a changé depuis : ces quotas ne sont pas les siens.
    fn outdated(&self) -> bool {
        self.key != KEY_CHANGES.load(Ordering::Relaxed)
    }

    fn save(&self) {
        if self.outdated() {
            return;
        }
        if let Some(path) = Self::path() {
            // Perdu, ce compte ne coûte qu'un essai refusé de plus.
            let _ = voxbridge_paths::write_atomic(&path, self.format().as_bytes());
        }
    }
}

/// La clé Gemini change : les quotas retenus, du jour et par minute, étaient
/// ceux de l'ancienne.
pub(crate) fn forget_gemini_quotas() {
    KEY_CHANGES.fetch_add(1, Ordering::Relaxed);
    PACERS.locked().clear();
    if let Some(path) = Exhausted::path() {
        // Sans fichier, rien n'était retenu.
        let _ = std::fs::remove_file(path);
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

const POLL: Duration = Duration::from_millis(20);

/// Réglages d'une lecture : les voix de la chaîne, dans l'ordre (la
/// première, puis ses relais), et la sortie.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadSettings {
    pub voices: Vec<ReadVoice>,
    /// `node.name` de la sortie (défaut : sortie par défaut).
    pub output: Option<String>,
    /// Taille maximale d'un morceau (caractères).
    pub chunk_chars: usize,
    /// Comment dire certains mots.
    pub words: Vec<Word>,
}

/// Une voix de la chaîne, telle qu'elle lit.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadVoice {
    /// Modèle Gemini TTS et voix de sa bibliothèque.
    Gemini { model: String, voice: String },
    /// Voix de cet ordinateur ; `dir` : `None` tant qu'elle n'est pas
    /// téléchargée.
    Local {
        speaker: Speaker,
        dir: Option<PathBuf>,
    },
    /// Modèle de voix d'un service déclaré.
    Service(ServiceVoice),
    /// Choix qui ne peut pas lire : son nom, et pourquoi.
    Unavailable { name: String, why: String },
}

/// Modèle de voix d'un service déclaré, et sa voix.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceVoice {
    /// Identifiant du service (sa clé dans le trousseau).
    pub id: String,
    /// Déclaré sans clé : aucune n'est cherchée.
    pub keyless: bool,
    pub address: String,
    pub model: String,
    pub voice: String,
    /// « modèle · service ».
    pub name: String,
}

impl ReadSettings {
    /// D'après `chain`, la chaîne de la lecture ([`catalog::chain_of`]), telle
    /// qu'elle sert ([`catalog::active`] : siwis hors du français cède sa
    /// place à Pocket, les relais d'une voix locale dorment).
    pub fn new(cfg: &AppConfig, chain: &Chain) -> Self {
        let r = &cfg.reader;
        let langs = catalog::langs(cfg, Activity::Reading);
        let voices = catalog::active(Activity::Reading, chain, &langs, false)
            .iter()
            .filter(|s| s.slot == Slot::Voice)
            .flat_map(|s| {
                s.picks()
                    .map(|p| ReadVoice::of(s, p, &r.language, &cfg.services))
            })
            .collect();
        Self {
            voices,
            output: cfg.output_of(&r.output),
            chunk_chars: tts::MAX_CHUNK_CHARS,
            words: cfg.words.reading.clone(),
        }
    }

    /// Les voix d'une étape (choix puis relais), dans cette langue.
    pub fn of_step(
        step: &catalog::Step,
        lang: &Lang,
        services: &[ServiceConfig],
        words: &[Word],
    ) -> Self {
        Self {
            voices: step
                .picks()
                .map(|p| ReadVoice::of(step, p, lang, services))
                .collect(),
            output: None,
            chunk_chars: tts::MAX_CHUNK_CHARS,
            words: words.to_vec(),
        }
    }

    /// Les morceaux à lire : le texte tel qu'il se prononce, découpé.
    fn chunks_of(&self, text: &str) -> Vec<String> {
        tts::split_text(&words::replace(text, &self.words), self.chunk_chars)
    }

    /// Seulement les voix de ce lieu (« Écouter » une voix : Gemini ne
    /// passe pas à la voix locale).
    pub fn only(mut self, place: Place) -> Self {
        self.voices.retain(|v| v.place() == place);
        self
    }
}

/// Texte d'une demande à la voix d'un service au plus : OpenAI refuse au-delà
/// de 4 096 caractères, et un serveur qui n'envoie la voix qu'une fois
/// entière doit la faire avant que son silence ne compte comme une panne
/// (1 000 caractères : environ une minute de parole).
const SERVICE_CHARS: usize = 1_000;

impl ReadVoice {
    fn of(step: &catalog::Step, pick: &Pick, lang: &Lang, services: &[ServiceConfig]) -> Self {
        let voice = step.voice_or_default(pick, services);
        let model = pick
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let engine_name = |engine: &EngineId| {
            voxbridge_core::usages::engine_name(engine)
                .map_or_else(|| engine.to_string(), str::to_owned)
        };
        if let Some(local) = pick.engine.local_voice() {
            let pocket = step
                .voice_or_default(&Pick::engine(EngineId::Pocket), services)
                .unwrap_or_default();
            return match Speaker::new(local, lang, &pocket) {
                Some(speaker) => Self::Local {
                    speaker,
                    dir: local_voice::installed(local, lang, &pocket).map(|(_, dir)| dir),
                },
                None => Self::Unavailable {
                    name: local.label().to_owned(),
                    why: tr!("reader.doesnt_read_this_language", local.label()),
                },
            };
        }
        match (&pick.engine, model) {
            (EngineId::Gemini(GeminiFamily::Speech), Some(model)) => Self::Gemini {
                model: model.to_owned(),
                voice: voice.unwrap_or_default(),
            },
            (EngineId::Service(id), Some(model)) => {
                let Some(service) = services.iter().find(|s| &s.id == id) else {
                    return Self::Unavailable {
                        name: model.to_owned(),
                        why: tr!("common.the_service_of_was_removed"),
                    };
                };
                let name = service.label(model);
                match voice {
                    Some(voice) => Self::Service(ServiceVoice {
                        id: id.clone(),
                        keyless: service.keyless,
                        address: service.base_url.clone(),
                        model: model.to_owned(),
                        voice,
                        name,
                    }),
                    None => Self::Unavailable {
                        why: tr!("reader.no_voice_chosen_for"),
                        name,
                    },
                }
            }
            (engine, None) if engine.place() != Place::Local => Self::Unavailable {
                name: engine_name(engine),
                why: tr!("reader.no_model_chosen_for", engine_name(engine)),
            },
            (engine, _) => {
                let name = engine_name(engine);
                let why = tr!("reader.doesnt_read_aloud");
                Self::Unavailable { name, why }
            }
        }
    }

    /// Texte que cette voix accepte en une demande.
    fn max_chars(&self) -> usize {
        match self {
            Self::Service(_) => SERVICE_CHARS,
            _ => usize::MAX,
        }
    }

    fn place(&self) -> Place {
        match self {
            Self::Gemini { .. } => Place::Google,
            Self::Local { .. } => Place::Local,
            Self::Service(_) | Self::Unavailable { .. } => Place::Service,
        }
    }

    /// « Gemini 2.5 Flash TTS », « Pocket Estelle ».
    pub fn name(&self) -> String {
        match self {
            Self::Gemini { model, .. } => models::label(model),
            Self::Local { speaker, .. } => speaker.label(),
            Self::Service(s) => s.name.clone(),
            Self::Unavailable { name, .. } => name.clone(),
        }
    }

    /// Pourquoi cette voix ne peut pas lire, s'il y a lieu.
    fn standby(&self, key: bool) -> Option<String> {
        match self {
            Self::Gemini { .. } if !key => Some(crate::i18n::no_gemini_key().to_owned()),
            Self::Local { dir: None, .. } => Some(local_missing().to_owned()),
            Self::Unavailable { why, .. } => Some(why.clone()),
            _ => None,
        }
    }
}

/// Première voix prête à partir de `from`, et son rang.
fn ready_from(voices: &[ReadVoice], from: usize, key: bool) -> Option<usize> {
    (from..voices.len()).find(|&i| voices[i].standby(key).is_none())
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReaderEvent {
    /// Synthèse du morceau `index` (à partir de 1) sur `total`.
    Chunk { index: usize, total: usize },
    /// Quota Gemini atteint : nouvel essai dans `seconds`.
    Waiting { seconds: u64 },
    /// Information (changement de modèle ou de moteur).
    Notice(String),
    /// Pas de clé Gemini : le relais `reader` (voix locale ou service) lit
    /// dès le début (prévu d'avance, l'interface le dit déjà).
    NoKey { reader: String },
    /// Tout a été lu.
    Finished,
    /// Échec de la synthèse : ce qui a déjà été reçu est encore lu, puis
    /// [`ReaderEvent::Finished`] arrive.
    Failed(String),
}

/// Bloc d'audio et sa fréquence.
struct Block {
    rate: u32,
    samples: Vec<f32>,
}

/// État commun aux threads d'une lecture.
#[derive(Default)]
struct Shared {
    cancel: AtomicBool,
    /// Échantillons reçus mais pas encore versés dans le ring.
    pending: AtomicUsize,
    /// Fréquence du dernier bloc reçu (0 : aucun encore).
    rate: AtomicU32,
    /// Échantillons reçus depuis le début.
    voiced: AtomicUsize,
    /// Compteurs du flux PipeWire en cours (ouvert au premier bloc).
    stats: Mutex<Option<Arc<SpeechStats>>>,
    /// Trous des flux précédents (changement de fréquence).
    past_underruns: AtomicU64,
    /// Rang du dernier flux ouvert par cette lecture (0 : aucun).
    opened: AtomicU64,
}

/// Rang du dernier flux de lecture ouvert : un seul joue à la fois, le
/// suivant remplace le précédent.
static LAST_STREAM: AtomicU64 = AtomicU64::new(0);

impl Shared {
    fn stats(&self) -> Option<Arc<SpeechStats>> {
        self.stats.locked().clone()
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Ferme le flux de cette lecture, sauf si une autre l'a remplacé.
    fn close_stream(&self, pw: &SharedPw) {
        let pw = crate::flows::lock(pw);
        let ours = self.opened.load(Ordering::Relaxed);
        if ours != 0 && ours == LAST_STREAM.load(Ordering::Relaxed) {
            let _ = pw.stop_speech();
        }
    }

    /// Envoie un bloc de voix à la lecture ; faux : plus personne n'écoute.
    fn push(&self, blocks: &mpsc::Sender<Block>, rate: u32, samples: &[f32]) -> bool {
        self.rate.store(rate, Ordering::Relaxed);
        self.pending.fetch_add(samples.len(), Ordering::Relaxed);
        self.voiced.fetch_add(samples.len(), Ordering::Relaxed);
        blocks
            .send(Block {
                rate,
                samples: samples.to_vec(),
            })
            .is_ok()
    }
}

pub struct ReaderHandle {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    pw: SharedPw,
}

impl ReaderHandle {
    /// Trous dans la lecture (manque d'audio avant la fin du texte).
    pub fn underruns(&self) -> u64 {
        self.shared.past_underruns.load(Ordering::Relaxed)
            + self
                .shared
                .stats()
                .map_or(0, |s| s.underruns.load(Ordering::Relaxed))
    }

    /// Arrête la lecture : le son se coupe tout de suite. Les threads se
    /// terminent d'eux-mêmes sans être attendus (une requête en cours de
    /// connexion peut mettre jusqu'à son délai à rendre la main).
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        self.shared.close_stream(&self.pw);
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

/// Lance la lecture de `text` (clé Gemini facultative avec la voix locale).
/// Les événements arrivent sur `events`, suivis d'un appel à `notify`
/// (rafraîchissement de l'interface).
pub fn start(
    pw: SharedPw,
    api_key: Option<String>,
    text: &str,
    settings: ReadSettings,
    events: mpsc::Sender<ReaderEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
) -> Result<ReaderHandle> {
    let chunks = settings.chunks_of(text);
    anyhow::ensure!(
        !chunks.is_empty(),
        "{}",
        tr!("reader.nothing_to_read_the_text_is")
    );
    let first = settings
        .voices
        .first()
        .ok_or_else(|| anyhow::anyhow!(tr!("reader.no_voice_chosen")))?;
    if ready_from(&settings.voices, 0, api_key.is_some()).is_none() {
        anyhow::bail!(first.standby(api_key.is_some()).unwrap_or_default());
    }
    let shared = Arc::new(Shared::default());
    let (blocks_tx, blocks_rx) = mpsc::channel::<Block>();
    let send = {
        let (events, notify) = (events.clone(), notify.clone());
        move |event: ReaderEvent| {
            let _ = events.send(event);
            notify();
        }
    };
    let output = settings.output.clone();
    let synth = {
        let (shared, send) = (shared.clone(), send.clone());
        std::thread::Builder::new()
            .name("lecture-synthese".into())
            .spawn(move || {
                let result = guarded(|| {
                    let key = api_key.as_deref();
                    synthesize(key, &chunks, &settings, &shared, &blocks_tx, &send)
                });
                if let Err(message) = result {
                    send(ReaderEvent::Failed(message));
                }
                // `blocks_tx` est relâché ici : l'alimentation sait que tout est reçu.
            })?
    };
    let feeder = {
        let (shared, pw) = (shared.clone(), pw.clone());
        std::thread::Builder::new()
            .name("lecture-alimentation".into())
            .spawn(move || {
                let fed = guarded(|| feed(&pw, output.as_deref(), blocks_rx, &shared));
                match fed {
                    Ok(true) => send(ReaderEvent::Finished),
                    Ok(false) => {}
                    Err(message) => {
                        // Plus rien ne sera lu : la synthèse s'arrête aussi.
                        shared.cancel.store(true, Ordering::Relaxed);
                        send(ReaderEvent::Failed(message));
                        send(ReaderEvent::Finished);
                    }
                }
            })?
    };
    Ok(ReaderHandle {
        shared,
        threads: vec![synth, feeder],
        pw,
    })
}

/// Reçoit un bloc de voix : sa fréquence et ses échantillons.
pub(crate) type Sink<'a> = &'a mut dyn FnMut(u32, &[f32]) -> Result<(), String>;

/// Synthétise `text` sans le jouer : chaque bloc (fréquence, échantillons)
/// va à `sink` dès qu'il arrive, avec les relais et les quotas de la
/// lecture. `stop` arrête.
pub(crate) fn render(
    api_key: Option<&str>,
    text: &str,
    settings: &ReadSettings,
    stop: &dyn Fn() -> bool,
    notice: &dyn Fn(String),
    sink: Sink<'_>,
) -> Result<(), String> {
    let chunks = settings.chunks_of(text);
    if chunks.is_empty() {
        return Ok(());
    }
    let first = settings
        .voices
        .first()
        .ok_or_else(|| tr!("reader.no_voice_chosen").to_owned())?;
    if ready_from(&settings.voices, 0, api_key.is_some()).is_none() {
        return Err(first.standby(api_key.is_some()).unwrap_or_default());
    }
    let shared = Arc::new(Shared::default());
    let (blocks_tx, blocks) = mpsc::channel::<Block>();
    let (events_tx, events) = mpsc::channel();
    std::thread::scope(|scope| {
        let synth = {
            let (shared, chunks) = (shared.clone(), &chunks);
            scope.spawn(move || {
                let send = move |event| {
                    let _ = events_tx.send(event);
                };
                synthesize(api_key, chunks, settings, &shared, &blocks_tx, &send)
            })
        };
        let mut failure = None;
        loop {
            let block = blocks.recv_timeout(POLL);
            for event in events.try_iter() {
                match event {
                    ReaderEvent::Notice(message) => notice(message),
                    ReaderEvent::NoKey { reader } => {
                        notice(describe(&ReaderEvent::NoKey { reader }))
                    }
                    // Sans le nombre de secondes : redit à chaque attente.
                    ReaderEvent::Waiting { .. } => {
                        notice(tr!("reader.waiting_for_the_minute_quota").to_owned());
                    }
                    _ => {}
                }
            }
            if stop() {
                shared.cancel.store(true, Ordering::Relaxed);
            }
            match block {
                Ok(block) => {
                    shared
                        .pending
                        .fetch_sub(block.samples.len(), Ordering::Relaxed);
                    if !shared.cancelled()
                        && let Err(e) = sink(block.rate, &block.samples)
                    {
                        failure = Some(e);
                        shared.cancel.store(true, Ordering::Relaxed);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let synthesized = synth
            .join()
            .unwrap_or_else(|_| Err(tr!("reader.synthesis_interrupted").to_owned()));
        failure.map_or(synthesized, Err)
    })
}

/// Lecteur de blocs produits au fil de l'eau (voir [`render`]).
pub(crate) struct Player {
    blocks: Option<mpsc::Sender<Block>>,
    shared: Arc<Shared>,
    join: Option<JoinHandle<Result<bool, String>>>,
    pw: SharedPw,
}

impl Player {
    pub(crate) fn start(pw: SharedPw, output: Option<String>) -> Self {
        let shared = Arc::new(Shared::default());
        let (blocks, rx) = mpsc::channel();
        let join = {
            let (shared, pw) = (shared.clone(), pw.clone());
            std::thread::spawn(move || guarded(|| feed(&pw, output.as_deref(), rx, &shared)))
        };
        Self {
            blocks: Some(blocks),
            shared,
            join: Some(join),
            pw,
        }
    }

    pub(crate) fn push(&self, rate: u32, samples: &[f32]) {
        if let Some(blocks) = &self.blocks {
            self.shared.push(blocks, rate, samples);
        }
    }

    /// Retient celui qui produit la voix tant qu'il reste plus que le ring à
    /// jouer (l'avance de la synthèse, elle, reste chez lui), ou jusqu'à ce
    /// que `stop` le dise. Erreur : la sortie ne joue plus, [`Self::finish`]
    /// dit pourquoi.
    pub(crate) fn wait_room(&self, stop: &dyn Fn() -> bool) -> Result<(), String> {
        let room = Duration::from_secs(RING_SECONDS as u64);
        while !stop() {
            if self.join.as_ref().is_none_or(JoinHandle::is_finished) {
                return Err(tr!("reader.the_output_no_longer_plays").to_owned());
            }
            if ahead(&self.shared) <= room {
                break;
            }
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    /// Attend la fin de la lecture, ou la coupe dès que `stop` le dit.
    pub(crate) fn finish(mut self, stop: &dyn Fn() -> bool) -> Result<(), String> {
        self.blocks = None;
        while self.join.as_ref().is_some_and(|j| !j.is_finished()) {
            if stop() {
                return Ok(());
            }
            std::thread::sleep(POLL);
        }
        let joined = self.join.take().map(JoinHandle::join);
        // Tout est joué : le flux ne reste pas ouvert sur du silence.
        self.shared.close_stream(&self.pw);
        match joined {
            Some(Ok(result)) => result.map(|_| ()),
            _ => Ok(()),
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Abandonné en cours de lecture : le son se coupe.
        if self.join.is_some() {
            self.shared.cancel.store(true, Ordering::Relaxed);
            self.shared.close_stream(&self.pw);
        }
    }
}

fn local_missing() -> &'static str {
    tr!("reader.the_chosen_local_voice_is_missing")
}

/// Audio d'avance (file + ring), en durée, à la fréquence de ce qui arrive.
fn ahead(shared: &Shared) -> Duration {
    let queued = shared
        .stats()
        .map_or(0, |s| s.queued.load(Ordering::Relaxed));
    let samples = shared.pending.load(Ordering::Relaxed) + queued;
    // Rien de reçu : rien d'avance, quelle que soit la fréquence.
    let rate = shared.rate.load(Ordering::Relaxed).max(1);
    Duration::from_secs_f64(samples as f64 / f64::from(rate))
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

/// Gemini ne peut pas lire ce morceau : raison, pour le relais.
enum Gemini {
    Done,
    Cancelled,
    Unavailable(String),
}

fn synthesize(
    api_key: Option<&str>,
    chunks: &[String],
    settings: &ReadSettings,
    shared: &Arc<Shared>,
    blocks: &mpsc::Sender<Block>,
    send: &impl Fn(ReaderEvent),
) -> Result<(), String> {
    let mut exhausted = Exhausted::load();
    let voices = &settings.voices;
    let key = api_key.is_some();
    // Voix de cet ordinateur et services, prêts par rang.
    let mut loaded: Vec<Option<Loaded>> = voices.iter().map(|_| None).collect();
    // La voix qui lit ; un relais qui a pris la main la garde.
    let Some(mut at) = ready_from(voices, 0, key) else {
        return Err(local_missing().into());
    };
    if at > 0 {
        let name = voices[at].name();
        match voices[0].standby(key) {
            // Prévu d'avance : l'interface le dit déjà.
            Some(_) if matches!(voices[0], ReadVoice::Gemini { .. }) && !key => {
                send(ReaderEvent::NoKey { reader: name });
            }
            why => {
                let why = why.unwrap_or_default();
                send(ReaderEvent::Notice(tr!("reader.reads_instead")));
            }
        }
    }
    for (i, chunk) in chunks.iter().enumerate() {
        // Le passage, en autant de demandes que la voix en veut ; un relais
        // reprend au morceau refusé, avec tout ce qui le suit.
        let mut rest = chunk.as_str();
        let mut announced = false;
        let announce = || {
            send(ReaderEvent::Chunk {
                index: i + 1,
                total: chunks.len(),
            });
        };
        while !rest.is_empty() {
            // Avant chaque demande : ce qui est demandé d'avance est perdu si
            // l'on arrête.
            while ahead(shared) > AHEAD {
                if !wait(Duration::from_millis(500), &shared.cancel) {
                    return Ok(());
                }
            }
            if !announced {
                announced = true;
                announce();
            }
            let (part, after) = split_head(rest, voices[at].max_chars());
            let before = shared.voiced.load(Ordering::Relaxed);
            let failed = match &voices[at] {
                ReadVoice::Gemini { model, voice } => {
                    let key = api_key.unwrap_or_default();
                    let gemini = GeminiVoice { key, model, voice };
                    match gemini.chunk(&part, &mut exhausted, shared, blocks, send, &announce) {
                        Gemini::Done => None,
                        Gemini::Cancelled => return Ok(()),
                        Gemini::Unavailable(reason) => Some(reason),
                    }
                }
                ReadVoice::Local { speaker, dir } => {
                    local_voice(&mut loaded[at], *speaker, dir.as_deref())
                        .and_then(|voice| local_chunk(voice, &part, shared, blocks))
                        .err()
                }
                ReadVoice::Service(s) => {
                    let voice = loaded[at].get_or_insert_with(|| {
                        match secrets::sending_key(&s.id, &s.name, s.keyless) {
                            Ok(key) => {
                                Loaded::Service(Box::new(AudioService::new(&s.address, key)))
                            }
                            Err(why) => Loaded::NoKey(why),
                        }
                    });
                    match voice {
                        Loaded::Service(audio) => {
                            service_chunk(audio, s, &part, shared, blocks).err()
                        }
                        Loaded::NoKey(why) => Some(why.clone()),
                        Loaded::Local(_) => unreachable!("service prêt juste avant"),
                    }
                }
                ReadVoice::Unavailable { why, .. } => Some(why.clone()),
            };
            if shared.cancelled() {
                return Ok(());
            }
            // Une réponse sans aucun son n'est pas une lecture, sauf s'il n'y
            // avait rien à prononcer. Une voix de cet ordinateur passe ce
            // qu'elle ne sait pas dire.
            let silent = shared.voiced.load(Ordering::Relaxed) == before
                && voices[at].place() != Place::Local
                && part.chars().any(char::is_alphanumeric);
            let reason = match failed {
                Some(reason) => reason,
                None if silent => {
                    let (name, colon) = (voices[at].name(), crate::i18n::colon());
                    format!("{name}{colon}{}", tr!("reader.no_sound_received"))
                }
                None => {
                    rest = after;
                    continue;
                }
            };
            // Au relais suivant qui peut lire.
            let Some(next) = ready_from(voices, at + 1, key) else {
                return Err(match voices.get(at + 1).and_then(|v| v.standby(key)) {
                    Some(why) => format!("{reason} ({why})"),
                    None => reason,
                });
            };
            at = next;
            announced = false;
            let name = voices[at].name();
            send(ReaderEvent::Notice(tr!("reader.takes_over")));
        }
    }
    Ok(())
}

/// Début de `text` qu'une voix prend en une demande, et ce qui reste après.
fn split_head(text: &str, max_chars: usize) -> (String, &str) {
    let head = tts::split_text(text, max_chars)
        .into_iter()
        .next()
        .unwrap_or_default();
    let end = text.find(&head).map_or(text.len(), |i| i + head.len());
    (head, text[end..].trim_start())
}

/// Voix prête à lire, par rang de la chaîne.
enum Loaded {
    Local(Voice),
    Service(Box<AudioService>),
    /// Service sans sa clé : pourquoi rien ne lui est envoyé.
    NoKey(String),
}

/// Lit `chunk` avec le modèle de voix d'un service ; sinon, pourquoi il ne
/// peut pas (le relais reprend le morceau : son début peut être entendu
/// deux fois).
fn service_chunk(
    audio: &AudioService,
    s: &ServiceVoice,
    chunk: &str,
    shared: &Shared,
    blocks: &mpsc::Sender<Block>,
) -> Result<(), String> {
    audio
        .speak(
            &s.model,
            &s.voice,
            chunk,
            &shared.cancel,
            |rate, samples| shared.push(blocks, rate, samples),
        )
        .map_err(|e| format!("{}{}{e}", s.name, crate::i18n::colon()))
}

/// La voix de cet ordinateur, chargée à sa première demande.
fn local_voice<'a>(
    loaded: &'a mut Option<Loaded>,
    speaker: Speaker,
    dir: Option<&Path>,
) -> Result<&'a mut Voice, String> {
    if loaded.is_none() {
        let dir = dir.ok_or_else(local_missing)?;
        *loaded = Some(Loaded::Local(Voice::load(speaker, dir)?));
    }
    match loaded {
        Some(Loaded::Local(voice)) => Ok(voice),
        _ => unreachable!("voix chargée juste avant"),
    }
}

/// Lit `chunk` avec une voix de cet ordinateur.
fn local_chunk(
    voice: &mut Voice,
    chunk: &str,
    shared: &Arc<Shared>,
    blocks: &mpsc::Sender<Block>,
) -> Result<(), String> {
    let rate = voice.sample_rate();
    let (shared, blocks) = (shared.clone(), blocks.clone());
    voice.speak(chunk, move |samples| {
        shared.push(&blocks, rate, samples) && !shared.cancelled()
    })
}

/// Un modèle Gemini TTS, sa voix et la clé.
struct GeminiVoice<'a> {
    key: &'a str,
    model: &'a str,
    voice: &'a str,
}

impl GeminiVoice<'_> {
    /// Lit `chunk` (quotas gérés) ; sinon, pourquoi ce modèle ne peut pas.
    /// `announce` : redit le passage après une attente.
    fn chunk(
        &self,
        chunk: &str,
        exhausted: &mut Exhausted,
        shared: &Shared,
        blocks: &mpsc::Sender<Block>,
        send: &impl Fn(ReaderEvent),
        announce: &impl Fn(),
    ) -> Gemini {
        let model = self.model;
        let used_up = |until: Duration| {
            let (name, back) = (models::label(model), hours_minutes(until));
            Gemini::Unavailable(tr!("reader.quota_for_used_up_back"))
        };
        let back = exhausted.remaining(model, unix_now());
        if !back.is_zero() {
            return used_up(back);
        }
        let mut attempt = 1;
        // À attendre d'abord, après un refus.
        let mut imposed = Duration::ZERO;
        loop {
            let delay = || match std::mem::take(&mut imposed) {
                Duration::ZERO => with_pacer(model, |p| p.take(Instant::now())),
                imposed => imposed,
            };
            if !wait_turn(delay, &shared.cancel, send, announce) {
                return Gemini::Cancelled;
            }
            let result = tts::speak(
                self.key,
                model,
                self.voice,
                chunk,
                &shared.cancel,
                |samples| {
                    shared.push(blocks, TTS_RATE, samples);
                },
            );
            // Un refus pour quota arrive avant tout audio : relancer le morceau
            // (même modèle ou suivant) ne répète rien.
            match result {
                Ok(()) => return Gemini::Done,
                Err(TtsError::Cancelled) => return Gemini::Cancelled,
                // Quota épuisé pour longtemps : au relais, sans attendre.
                Err(TtsError::RateLimited {
                    retry_after, quota, ..
                }) if let Some(until) = exhausted_for(quota, retry_after) => {
                    exhausted.mark(model, unix_now() + until.as_secs());
                    exhausted.save();
                    return used_up(until);
                }
                // Quota par minute : le régulateur apprend la limite et règle
                // l'attente ; le délai annoncé par le serveur sert de plancher.
                Err(TtsError::RateLimited {
                    retry_after, quota, ..
                }) if attempt < QUOTA_ATTEMPTS => {
                    with_pacer(model, |p| p.learn(quota));
                    let floor = retry_after.unwrap_or_default().max(QUOTA_MIN_WAIT);
                    imposed = with_pacer(model, |p| p.delay(Instant::now())).max(floor);
                    attempt += 1;
                }
                // Réseau : le passage est repris par le relais (son début peut
                // être entendu deux fois).
                Err(TtsError::Network(e)) => {
                    return Gemini::Unavailable(tr!("reader.google_unreachable"));
                }
                Err(e) => return Gemini::Unavailable(e.to_string()),
            }
        }
    }
}

/// Attend, en le disant, tant que `delay` demande d'attendre, puis `announce`
/// s'il l'a fallu ; `false` : arrêté.
fn wait_turn(
    mut delay: impl FnMut() -> Duration,
    cancel: &AtomicBool,
    send: &impl Fn(ReaderEvent),
    announce: &impl Fn(),
) -> bool {
    let mut waited = false;
    loop {
        let delay = delay();
        if delay.is_zero() {
            if waited {
                announce();
            }
            return true;
        }
        waited = true;
        send(ReaderEvent::Waiting {
            seconds: delay.as_secs_f64().ceil() as u64,
        });
        if !wait(delay, cancel) {
            return false;
        }
    }
}

/// « 10 h 39 min », « 25 min », « 40 s ».
fn hours_minutes(d: Duration) -> String {
    let secs = d.as_secs();
    match (secs / 3600, secs % 3600 / 60) {
        (0, 0) => crate::i18n::seconds(secs as f64, 0),
        (0, m) => tr!("reader.min"),
        (h, m) => tr!("reader.h_min"),
    }
}

/// Sans rien jouer pendant ce temps alors qu'il y a à jouer, la sortie ne
/// joue plus (retirée : une sortie imposée n'est pas remplacée).
const STALL: Duration = Duration::from_secs(10);

/// Flux PipeWire ouvert pour une fréquence.
struct Stream {
    rate: u32,
    producer: rtrb::Producer<f32>,
    input_done: Arc<AtomicBool>,
    stats: Arc<SpeechStats>,
    /// Connexion à PipeWire perdue.
    lost: Arc<AtomicBool>,
    /// Échantillons joués à la dernière avance, et quand.
    moved: (u64, Instant),
}

impl Stream {
    /// Ouvre le flux ; `None` si la lecture est annulée. L'annulation est
    /// vérifiée sous le verrou de PipeWire, que `ReaderHandle::stop` prend
    /// après l'avoir signalée : un flux n'est jamais ouvert après l'arrêt (ni
    /// à la place de celui d'une lecture suivante).
    fn open(
        pw: &SharedPw,
        output: Option<&str>,
        rate: u32,
        shared: &Shared,
    ) -> Result<Option<Self>, String> {
        let (producer, consumer) = rtrb::RingBuffer::new(rate as usize * RING_SECONDS);
        let input_done = Arc::new(AtomicBool::new(false));
        let pw = crate::flows::lock(pw);
        if shared.cancelled() {
            return Ok(None);
        }
        let stats = pw
            .start_speech(consumer, rate, output, input_done.clone())
            .map_err(|e| e.to_string())?;
        // Sous le verrou de PipeWire, comme sa lecture par `close_stream`.
        let rank = LAST_STREAM.fetch_add(1, Ordering::Relaxed) + 1;
        shared.opened.store(rank, Ordering::Relaxed);
        Ok(Some(Self {
            rate,
            producer,
            input_done,
            stats,
            lost: pw.lost_flag(),
            moved: (0, Instant::now()),
        }))
    }

    /// Erreur quand le son à jouer n'avance plus : sans elle, la lecture
    /// resterait « en cours » sans fin.
    fn check(&mut self) -> Result<(), String> {
        if self.lost.load(Ordering::Relaxed) {
            return Err(AudioError::Lost.to_string());
        }
        let played = self.stats.played.load(Ordering::Relaxed);
        let queued = self.producer.buffer().capacity() - self.producer.slots();
        // Sous le pré-remplissage, le flux attend la suite : rien d'anormal.
        let done = self.input_done.load(Ordering::Relaxed);
        let due = queued >= self.rate as usize / 5 || (done && queued > 0);
        if !due || played != self.moved.0 {
            self.moved = (played, Instant::now());
        } else if self.moved.1.elapsed() >= STALL {
            return Err(tr!("reader.the_output_no_longer_plays").to_owned());
        }
        Ok(())
    }

    /// Attend que tout ce qui a été écrit soit joué ; faux si annulé.
    fn drain(&mut self, shared: &Shared) -> Result<bool, String> {
        self.input_done.store(true, Ordering::Release);
        while self.producer.slots() < self.producer.buffer().capacity()
            || self.stats.queued.load(Ordering::Relaxed) > 0
        {
            if shared.cancelled() {
                return Ok(false);
            }
            self.check()?;
            std::thread::sleep(POLL);
        }
        // Laisse sortir les derniers cycles déjà remis à PipeWire.
        std::thread::sleep(Duration::from_millis(300));
        Ok(true)
    }
}

/// Verse les blocs reçus dans le ring au rythme de la lecture ; ouvre le flux
/// au premier bloc et le rouvre quand la fréquence change. Vrai si tout a été
/// joué (fin normale), faux si la lecture a été annulée.
fn feed(
    pw: &SharedPw,
    output: Option<&str>,
    blocks: mpsc::Receiver<Block>,
    shared: &Shared,
) -> Result<bool, String> {
    let mut stream: Option<Stream> = None;
    let mut current: Vec<f32> = Vec::new();
    let mut offset = 0;
    let mut received_all = false;
    loop {
        if shared.cancelled() {
            return Ok(false);
        }
        if let Some(s) = stream.as_mut() {
            s.check()?;
        }
        if offset == current.len() && !received_all {
            match blocks.recv_timeout(POLL) {
                Ok(block) => {
                    if stream.as_ref().map(|s| s.rate) != Some(block.rate) {
                        if let Some(mut old) = stream.take() {
                            if !old.drain(shared)? {
                                return Ok(false);
                            }
                            shared.past_underruns.fetch_add(
                                old.stats.underruns.load(Ordering::Relaxed),
                                Ordering::Relaxed,
                            );
                        }
                        let Some(new) = Stream::open(pw, output, block.rate, shared)? else {
                            return Ok(false);
                        };
                        *shared.stats.locked() = Some(new.stats.clone());
                        stream = Some(new);
                    }
                    current = block.samples;
                    offset = 0;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => received_all = true,
            }
        }
        if offset < current.len()
            && let Some(s) = stream.as_mut()
        {
            let n = s.producer.slots().min(current.len() - offset);
            if n > 0
                && let Ok(chunk) = s.producer.write_chunk_uninit(n)
            {
                let written = chunk.fill_from_iter(current[offset..offset + n].iter().copied());
                offset += written;
                shared.pending.fetch_sub(written, Ordering::Relaxed);
            } else {
                std::thread::sleep(POLL);
            }
            continue;
        }
        if received_all {
            return stream.map_or(Ok(true), |mut s| s.drain(shared));
        }
    }
}

// ------------------------------------------------------- ligne de commande

/// `voxbridge read` : lit le texte et rend la main à la fin (ou sur Ctrl+C).
pub fn run_cli(text: &str, settings: ReadSettings) -> Result<()> {
    let online = |v: &ReadVoice| matches!(v, ReadVoice::Gemini { .. });
    let api_key = crate::secrets::gemini_key_or_say(settings.voices.iter().any(online));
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
        ReaderEvent::NoKey { reader } => tr!("reader.no_gemini_key_reads_instead"),
        ReaderEvent::Finished => "lecture terminée".into(),
        ReaderEvent::Failed(message) => format!("échec : {message}"),
    }
}

/// `voxbridge download-voice` : télécharge une voix locale.
pub fn download_voice_cli(voice: LocalVoice) -> Result<()> {
    let name = voice.label();
    if let Some(dir) = local_voice::dir(voice) {
        println!("voix locale {name} déjà présente : {}", dir.display());
        return Ok(());
    }
    let mut last = None;
    let dir = local_voice::download(
        voice,
        |p| {
            let step = (p.file.clone(), p.done * 20 / p.total.max(1));
            if last.as_ref() != Some(&step) {
                println!("{:>3} %  {}", p.done * 100 / p.total.max(1), p.file);
                last = Some(step);
            }
        },
        &AtomicBool::new(false),
    )
    .map_err(anyhow::Error::msg)?;
    println!("voix locale {name} prête : {}", dir.display());
    Ok(())
}

/// `voxbridge voices` : voix Gemini en français.
pub fn list_voices_cli(languages: &[&str]) -> Result<()> {
    let api_key = crate::secrets::require_gemini().map_err(anyhow::Error::msg)?;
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

    /// La liste change ce qui se prononce, pour la lecture comme pour les
    /// workflows.
    #[test]
    fn the_words_change_what_is_read() {
        let word = |from: &str, to: &str| Word {
            from: from.into(),
            to: to.into(),
        };
        let mut cfg = AppConfig::default();
        cfg.words.reading = vec![word("Hibiki", "Ibiki")];
        cfg.words.dictation = vec![word("lit", "lu")];
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Reading);
        let settings = ReadSettings::new(&cfg, &chain);
        assert_eq!(settings.chunks_of("Hibiki lit."), ["Ibiki lit."]);
        let step = catalog::Step::new(Slot::Voice, Pick::engine(EngineId::Siwis));
        let fr = Lang::new("fr");
        let settings = ReadSettings::of_step(&step, &fr, &[], &cfg.words.reading);
        assert_eq!(settings.chunks_of("Hibiki lit."), ["Ibiki lit."]);
    }

    /// Sans sortie à elle, la lecture passe par celle des Réglages.
    #[test]
    fn reading_follows_the_common_output() {
        let mut cfg = AppConfig::default();
        cfg.audio.output = Some("commune".into());
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Reading);
        assert_eq!(
            ReadSettings::new(&cfg, &chain).output.as_deref(),
            Some("commune")
        );
        cfg.reader.output = Some("casque".into());
        assert_eq!(
            ReadSettings::new(&cfg, &chain).output.as_deref(),
            Some("casque")
        );
    }

    /// Un service qui répond sans aucun son : la lecture le dit (ou passe au
    /// relais), sauf quand il n'y avait rien à prononcer.
    #[test]
    fn an_answer_without_sound_is_not_a_reading() {
        use crate::services::http::testing::{http, serve};
        use voxbridge_core::config::{Capability, ServiceModel, TriageProtocol};

        let silent = http("200 OK", "content-type: audio/pcm\r\n", b"");
        let read = |text: &str| {
            let (url, _received) = serve(vec![silent.clone()]);
            let service = ServiceConfig {
                id: "s".into(),
                name: "essai".into(),
                protocol: TriageProtocol::Chat,
                base_url: url,
                models: vec![ServiceModel {
                    id: "m".into(),
                    capability: Capability::Speech,
                    voices: vec!["v".into()],
                    ..ServiceModel::default()
                }],
                keyless: true,
            };
            let pick = Pick::new(EngineId::Service("s".into()), Some("m".into()));
            let step = catalog::Step::new(Slot::Voice, pick);
            let settings = ReadSettings::of_step(&step, &Lang::new("fr-FR"), &[service], &[]);
            render(
                None,
                text,
                &settings,
                &|| false,
                &|_| {},
                &mut |_, _| Ok(()),
            )
        };
        assert!(read("Bonjour.").unwrap_err().contains("essai"));
        assert_eq!(read("…"), Ok(()));
    }

    /// Tant que rien n'est joué, les demandes s'arrêtent à l'avance permise,
    /// même à l'intérieur d'un passage.
    #[test]
    fn requests_wait_for_what_is_already_voiced() {
        use crate::services::http::testing::{http, serve};

        // Chaque réponse : 100 s de son.
        let long = http(
            "200 OK",
            "content-type: audio/pcm\r\n",
            vec![0u8; TTS_RATE as usize * 2 * 100],
        );
        let (url, requests) = serve(vec![long; 3]);
        let settings = ReadSettings {
            voices: vec![ReadVoice::Service(ServiceVoice {
                id: "essai".into(),
                address: url,
                model: "tts".into(),
                voice: "nova".into(),
                name: "essai".into(),
                keyless: true,
            })],
            output: None,
            chunk_chars: tts::MAX_CHUNK_CHARS,
            words: Vec::new(),
        };
        // Un passage de trois demandes.
        let chunks = ["Une phrase. ".repeat(200).trim().to_owned()];
        let shared = Arc::new(Shared::default());
        let (blocks, _queued) = mpsc::channel();
        std::thread::scope(|scope| {
            let (shared, settings, chunks) = (&shared, &settings, &chunks);
            let synth =
                scope.spawn(move || synthesize(None, chunks, settings, shared, &blocks, &|_| {}));
            assert!(requests.recv_timeout(Duration::from_secs(10)).is_ok());
            assert!(requests.recv_timeout(Duration::from_secs(1)).is_err());
            shared.cancel.store(true, Ordering::Relaxed);
            assert_eq!(synth.join().expect("synthèse"), Ok(()));
        });
    }

    /// Un délai de plusieurs heures n'est pas celui d'un quota par minute : le
    /// relais lit, au lieu d'un long silence.
    #[test]
    fn a_long_delay_hands_over_even_when_the_period_is_unknown() {
        let s = Duration::from_secs;
        let (minute, day) = (Some((3, QuotaPeriod::Minute)), Some((10, QuotaPeriod::Day)));
        for (quota, delay, expected) in [
            (minute, Some(s(28)), None),
            (minute, None, None),
            (None, Some(s(28)), None),
            (None, None, None),
            (None, Some(s(36_000)), Some(s(36_000))),
            (day, Some(s(38_389)), Some(s(38_389))),
            // Le jour finit dans une minute.
            (day, Some(s(60)), Some(s(60))),
            (day, None, Some(DAY_FALLBACK)),
        ] {
            assert_eq!(exhausted_for(quota, delay), expected, "{quota:?} {delay:?}");
        }
    }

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
        assert_eq!(Exhausted::parse("x\ny=abc\n").until.len(), 0);
    }

    /// Deux blocs à des fréquences différentes (Gemini puis voix locale) vers
    /// un null sink de test, enregistré : le flux est rouvert et tout est joué
    /// avant la fin (rien de coupé au changement de flux ni à l'arrêt).
    /// `cargo test -p voxbridge-app -- --ignored rate_change`
    #[test]
    #[ignore = "session PipeWire requise (null sink de test)"]
    fn rate_change_reopens_the_stream() {
        use std::process::Command;

        let load = Command::new("pactl")
            .args([
                "load-module",
                "module-null-sink",
                "sink_name=voxtest_feed",
                "sink_properties=device.description=voxtest_feed",
            ])
            .output()
            .unwrap();
        let module = String::from_utf8(load.stdout).unwrap().trim().to_owned();
        let wav = std::env::temp_dir().join(format!("voxtest-feed-{}.wav", std::process::id()));
        // pw-record (parecord perd la fin de ses tampons à l'interruption).
        let mut recorder = Command::new("pw-record")
            .args([
                "--target",
                "voxtest_feed",
                "-P",
                "{ stream.capture.sink = true }",
                "--rate",
                "48000",
                "--channels",
                "1",
                "--format",
                "s16",
            ])
            .arg(&wav)
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let pw: SharedPw = Arc::new(Mutex::new(voxbridge_audio_pw::PwThread::spawn().unwrap()));
        let shared = Shared::default();
        let (tx, rx) = mpsc::channel();
        for rate in [24_000u32, 22_050] {
            let n = rate as usize / 2;
            let samples = (0..n)
                .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.1)
                .collect();
            shared.pending.fetch_add(n, Ordering::Relaxed);
            tx.send(Block { rate, samples }).unwrap();
        }
        drop(tx);
        let started = Instant::now();
        let result = feed(&pw, Some("voxtest_feed"), rx, &shared);
        let elapsed = started.elapsed();
        let queued = shared.stats().map(|s| s.queued.load(Ordering::Relaxed));
        let _ = crate::flows::lock(&pw).stop_speech();
        std::thread::sleep(Duration::from_millis(300));
        let _ = Command::new("kill")
            .args(["-INT", &recorder.id().to_string()])
            .status();
        let _ = recorder.wait();
        let _ = Command::new("pactl")
            .args(["unload-module", &module])
            .status();
        // Durée de son enregistrée (fenêtres de 10 ms au-dessus du bruit).
        let mut reader = hound::WavReader::open(&wav).unwrap();
        let samples: Vec<f32> = reader
            .samples::<i16>()
            .map(|s| f32::from(s.unwrap()) / 32768.0)
            .collect();
        if std::env::var_os("VOXTEST_KEEP_WAV").is_none() {
            let _ = std::fs::remove_file(&wav);
        }
        let heard = samples
            .chunks(480)
            .filter(|w| (w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32).sqrt() > 0.01)
            .count() as f32
            / 100.0;
        assert!(
            (0.95..1.1).contains(&heard),
            "son enregistré : {heard} s sur 1 s"
        );
        assert_eq!(result, Ok(true));
        // 0,5 s de chaque bloc, plus les deux attentes de fin de flux.
        assert!(elapsed >= Duration::from_millis(1_000), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        assert_eq!(shared.pending.load(Ordering::Relaxed), 0);
        assert_eq!(queued, Some(0));
        assert_eq!(shared.past_underruns.load(Ordering::Relaxed), 0);
    }

    /// « Arrêter » avant le premier son (voix encore en chargement) : la
    /// lecture s'arrête sans ouvrir de flux. Ne reproduit pas la course fermée
    /// dans `Stream::open` (bloc arrivé dans les ~20 ms entre la vérification
    /// de l'annulation et la réception) : il réussit aussi sans ce correctif.
    /// `cargo test -p voxbridge-app -- --ignored stop_before`
    #[test]
    #[ignore = "voix locale téléchargée et session PipeWire requises"]
    fn stop_before_the_first_sound_opens_no_stream() {
        use std::process::Command;

        let load = Command::new("pactl")
            .args([
                "load-module",
                "module-null-sink",
                "sink_name=voxtest_stop",
                "sink_properties=device.description=voxtest_stop",
            ])
            .output()
            .unwrap();
        let module = String::from_utf8(load.stdout).unwrap().trim().to_owned();
        let pw: SharedPw = Arc::new(Mutex::new(voxbridge_audio_pw::PwThread::spawn().unwrap()));
        let (speaker, dir) =
            local_voice::installed(LocalVoice::Pocket, &Lang::new("fr"), "estelle")
                .expect("voix absente");
        let settings = ReadSettings {
            voices: vec![ReadVoice::Local {
                speaker,
                dir: Some(dir),
            }],
            output: Some("voxtest_stop".into()),
            chunk_chars: tts::MAX_CHUNK_CHARS,
            words: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        let handle = start(
            pw.clone(),
            None,
            "Une première phrase. Une deuxième phrase.",
            settings,
            tx,
            Arc::new(|| {}),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let shared = handle.shared.clone();
        handle.stop();
        std::thread::sleep(Duration::from_millis(1_500));
        let _ = Command::new("pactl")
            .args(["unload-module", &module])
            .status();
        // Vérifié sur cette lecture (un autre voxbridge peut lire en même temps).
        assert!(
            shared.stats().is_none(),
            "flux de lecture ouvert après l'arrêt"
        );
        assert!(rx.try_iter().all(|e| e != ReaderEvent::Finished));
    }

    /// Une voix de service qui échoue passe la main au relais suivant, un
    /// autre service : son audio arrive à sa fréquence, avec sa voix.
    #[test]
    fn a_failing_service_voice_hands_over_to_the_next() {
        use crate::services::http::testing::{http, serve};

        let (down, _r) = serve(vec![http(
            "500 Internal Server Error",
            "content-type: application/json\r\n",
            r#"{"error": {"message": "surchargé"}}"#,
        )]);
        let pcm: Vec<u8> = [0i16, 8_192, -8_192, 16_384]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let (up, requests) = serve(vec![http(
            "200 OK",
            "content-type: audio/pcm;rate=22050;channels=1\r\n",
            &pcm,
        )]);
        let voice = |address: &str, model: &str| {
            ReadVoice::Service(ServiceVoice {
                id: "absent".into(),
                address: address.into(),
                model: model.into(),
                voice: "nova".into(),
                name: format!("{model} · Hébergeur"),
                keyless: true,
            })
        };
        let settings = ReadSettings {
            voices: vec![voice(&down, "lent"), voice(&up, "vif")],
            output: None,
            chunk_chars: tts::MAX_CHUNK_CHARS,
            words: Vec::new(),
        };
        let shared = Arc::new(Shared::default());
        let (blocks_tx, blocks) = mpsc::channel();
        let events = std::cell::RefCell::new(Vec::new());
        let chunks = ["Bonjour.".to_owned()];
        synthesize(None, &chunks, &settings, &shared, &blocks_tx, &|e| {
            events.borrow_mut().push(e)
        })
        .unwrap();
        let got: Vec<Block> = blocks.try_iter().collect();
        assert!(got.iter().all(|b| b.rate == 22_050));
        let samples: Vec<f32> = got.into_iter().flat_map(|b| b.samples).collect();
        assert_eq!(samples, [0.0, 0.25, -0.25, 0.5]);
        let notice = events.borrow().iter().find_map(|e| match e {
            ReaderEvent::Notice(n) => Some(n.clone()),
            _ => None,
        });
        let notice = notice.expect("le relais est annoncé");
        assert!(
            notice.contains("lent · Hébergeur") && notice.contains("vif"),
            "{notice}"
        );
        let sent = requests.recv().unwrap().body_text();
        assert!(
            sent.contains("\"voice\":\"nova\"") && sent.contains("\"model\":\"vif\""),
            "{sent}"
        );
    }

    /// Une voix de cet ordinateur qui ne se charge pas laisse la main, comme un
    /// service qui ne répond pas.
    #[test]
    fn a_broken_local_voice_gives_way() {
        use crate::services::http::testing::{http, serve};

        let (url, _requests) = serve(vec![http(
            "200 OK",
            "content-type: audio/pcm\r\n",
            [0u8; 4],
        )]);
        let empty = std::env::temp_dir().join(format!("vb-voix-vide-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        let settings = ReadSettings {
            voices: vec![
                ReadVoice::Local {
                    speaker: Speaker::Siwis,
                    dir: Some(empty.clone()),
                },
                ReadVoice::Service(ServiceVoice {
                    id: "absent".into(),
                    address: url,
                    model: "tts".into(),
                    voice: "nova".into(),
                    name: "secours".into(),
                    keyless: true,
                }),
            ],
            output: None,
            chunk_chars: tts::MAX_CHUNK_CHARS,
            words: Vec::new(),
        };
        let shared = Arc::new(Shared::default());
        let (blocks_tx, blocks) = mpsc::channel();
        let told = std::cell::Cell::new(false);
        let chunks = ["Bonjour.".to_owned()];
        let read = synthesize(None, &chunks, &settings, &shared, &blocks_tx, &|e| {
            told.set(told.get() || matches!(e, ReaderEvent::Notice(n) if n.contains("secours")));
        });
        std::fs::remove_dir_all(&empty).unwrap();
        assert_eq!(read, Ok(()));
        assert!(told.get() && blocks.try_iter().count() > 0);
    }

    /// L'avance se compte à la fréquence de la voix qui lit.
    #[test]
    fn what_is_ahead_is_counted_at_the_rate_received() {
        let shared = Shared::default();
        assert_eq!(ahead(&shared), Duration::ZERO);
        let (blocks, _queued) = mpsc::channel();
        shared.push(&blocks, 48_000, &[0.0; 48_000]);
        assert_eq!(ahead(&shared), Duration::from_secs(1));
    }

    /// Un passage trop long pour un service lui arrive en plusieurs demandes,
    /// sans rien perdre.
    #[test]
    fn a_service_gets_a_long_passage_in_several_requests() {
        use crate::services::http::testing::{http, serve};

        let ok = || http("200 OK", "content-type: audio/pcm\r\n", [0u8; 4]);
        let (url, requests) = serve(vec![ok(), ok(), ok()]);
        let settings = ReadSettings {
            voices: vec![ReadVoice::Service(ServiceVoice {
                id: "absent".into(),
                address: url,
                model: "tts".into(),
                voice: "nova".into(),
                name: "tts".into(),
                keyless: true,
            })],
            output: None,
            chunk_chars: tts::MAX_CHUNK_CHARS,
            words: Vec::new(),
        };
        let shared = Arc::new(Shared::default());
        let (blocks_tx, _blocks) = mpsc::channel();
        let text = "Une phrase. ".repeat(200).trim().to_owned();
        let chunks = [text.clone()];
        synthesize(None, &chunks, &settings, &shared, &blocks_tx, &|_| {}).unwrap();
        let inputs: Vec<String> = requests
            .try_iter()
            .map(|r| {
                let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
                body["input"].as_str().unwrap().to_owned()
            })
            .collect();
        assert_eq!(inputs.len(), 3);
        assert!(inputs.iter().all(|i| i.chars().count() <= SERVICE_CHARS));
        assert_eq!(inputs.join(" "), text);
    }

    /// Une voix sans limite reprend d'un bloc ce qu'une autre n'a pas lu.
    #[test]
    fn a_passage_is_cut_only_as_much_as_the_voice_needs() {
        let text = "Un. Deux.\n\nTrois. Quatre.";
        let (head, rest) = split_head(text, 10);
        assert_eq!((head.as_str(), rest), ("Un. Deux.", "Trois. Quatre."));
        let (head, rest) = split_head(text, usize::MAX);
        assert_eq!((head.as_str(), rest), (text, ""));
    }

    /// Demande après demande, rien n'est sauté, quels que soient les blancs.
    #[test]
    fn requests_taken_one_after_another_lose_nothing() {
        let letters = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace()).collect() };
        let texts = [
            "Un.  Deux  trois.\r\n\r\nQuatre.\n\n\nCinq.\tSix.",
            "- un\n- deux\n- trois\n- quatre et un mot vraiment trop long pour la voix",
            "你好。今天好吗？很好。\n\n再见！明天见。",
        ];
        for text in texts {
            for max in [3, 10, 25, usize::MAX] {
                let (mut said, mut rest) = (String::new(), text);
                while !rest.is_empty() {
                    let (part, after) = split_head(rest, max);
                    assert!(
                        !part.is_empty() && after.len() < rest.len(),
                        "{text:?} {max}"
                    );
                    said.push_str(&part);
                    rest = after;
                }
                assert_eq!(letters(&said), letters(text), "{text:?} {max}");
            }
        }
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

    /// L'attente finie, la page redit ce qui se lit.
    #[test]
    fn the_wait_for_the_quota_is_no_longer_shown_once_over() {
        let told = |delays: &[u64], stop: bool| {
            let mut delays = delays.iter().map(|&ms| Duration::from_millis(ms));
            let events = std::cell::RefCell::new(Vec::new());
            let go = wait_turn(
                || delays.next().unwrap_or_default(),
                &AtomicBool::new(stop),
                &|e| {
                    events
                        .borrow_mut()
                        .push(matches!(e, ReaderEvent::Waiting { .. }))
                },
                &|| events.borrow_mut().push(false),
            );
            (go, events.into_inner())
        };
        assert_eq!(told(&[20, 20], false), (true, vec![true, true, false]));
        assert_eq!(told(&[], false), (true, vec![]));
        assert_eq!(told(&[20], true), (false, vec![true]));
    }

    /// Un rendu (workflow) dit qu'il attend le quota par minute.
    #[test]
    fn rendering_says_it_waits_for_the_minute_quota() {
        let model = "essai-quota-minute";
        with_pacer(model, |p| {
            p.learn(Some((1, QuotaPeriod::Minute)));
            let _ = p.take(Instant::now());
        });
        // Sans attente imposée, `tts::speak` joindrait Google : on s'arrête là.
        assert!(!with_pacer(model, |p| p.delay(Instant::now())).is_zero());
        let step = catalog::Step::new(Slot::Voice, Pick::gemini(GeminiFamily::Speech, model));
        let settings = ReadSettings::of_step(&step, &Lang::new("fr-FR"), &[], &[]);
        let start = Instant::now();
        let notices = std::cell::RefCell::new(Vec::<String>::new());
        let done = render(
            Some("cle-factice"),
            "Bonjour.",
            &settings,
            &|| start.elapsed() > Duration::from_millis(500),
            &|n| notices.borrow_mut().push(n),
            &mut |_, _| Ok(()),
        );
        assert_eq!(done, Ok(()));
        assert_eq!(
            notices.borrow().first().map(String::as_str),
            Some(tr!("reader.waiting_for_the_minute_quota"))
        );
    }
}
