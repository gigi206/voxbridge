//! Dictée : maintenir le raccourci, parler, relâcher. Le micro n'est ouvert
//! que pendant l'appui ; le texte vient du moteur d'écoute de la chaîne de la
//! dictée ([`listeners`] : Gemini en direct, un moteur local, ou un service
//! qui transcrit l'énoncé entier ; ses relais dans l'ordre s'il échoue),
//! puis d'une correction facultative par un modèle texte, puis d'une
//! traduction facultative sur cet ordinateur.

pub(crate) mod focus;
mod gnome_keyboard;
mod hands_free;
mod key_names;
pub mod keymap;
pub mod launcher;
pub mod listeners;
pub(crate) mod local;
pub mod portal;
mod presses;
pub mod service;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxbridge_audio_pw::CaptureStats;
use voxbridge_core::catalog::{self, Activity, Chain, EngineId, GeminiFamily, Pick, Slot};
use voxbridge_core::config::{AppConfig, DictationOutput, DictationTrigger, Lang};
use voxbridge_core::local_translation::pieces;
use voxbridge_core::stt::{STT_RATE, SttEvent, dictation_text};
use voxbridge_core::words::{self, Word};
use voxbridge_gemini::stt::{GeminiStt, Mode, TranscribeConfig};
use voxbridge_gemini::text;

use crate::assistant::count_call;
use crate::flows::{SharedPw, lock, mic_or_default};
use crate::guarded::crash_of;
use crate::i18n::{self, tr};
use crate::listen_setup::gemini_languages;
use crate::subtitles::local_translation::LocalTranslator;
use hands_free::HandsFree;
pub(crate) use hands_free::{longest_minutes, silence_seconds};
pub use listeners::Listener;
use listeners::{Hosted, Relays};
use local::{LocalEngine, LocalUtterance};
pub use presses::Update;
use presses::{Cmd, Press, Waiting};

/// Cadence de lecture du micro pendant l'appui.
const TICK: Duration = Duration::from_millis(20);
/// Attente d'une commande entre deux appuis.
const IDLE_TICK: Duration = Duration::from_millis(200);
/// Audio encore capturé après le relâchement (fin de la dernière syllabe).
const RELEASE_TAIL: Duration = Duration::from_millis(100);
/// Ring du micro : 2 s (vidé toutes les 20 ms).
const RING: usize = STT_RATE as usize * 2;
/// Énoncé gardé pour un service ou les relais : 5 min au plus.
const KEEP_MAX: usize = STT_RATE as usize * 300;
/// Niveau envoyé à la bulle : 25 fois par seconde.
const LEVEL_EVERY: Duration = Duration::from_millis(40);
/// Appui sans son audible (crête sous −50 dBFS) : texte vide, sans moteur
/// (même seuil que Gemini, qui ne répond rien à du silence).
const SILENT_PEAK: f32 = 0.003;
/// Attente maximale du texte de Gemini après le relâchement. Le moteur
/// abandonne de lui-même avant : deux fois 3 s et l'ouverture d'une session
/// (4 s), l'appui coupé repartant une fois, tant qu'il en reste le temps.
const GEMINI_WAIT: Duration = Duration::from_secs(15);
/// Attente maximale de l'arrêt du thread de dictée.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// Correction suspendue après un refus pour le quota du jour ; le délai
/// annoncé avec lui est celui d'un autre quota (« 1 s », vu en vrai).
const QUOTA_PAUSE: Duration = Duration::from_secs(3600);
/// Attente de la traduction après le relâchement, chargement du modèle
/// compris (prêt en 0,7 s, 3 s relu du disque)…
const TRANSLATE_WAIT: Duration = Duration::from_secs(10);
/// … plus ceci par phrase (0,2 s mesurées).
const TRANSLATE_PIECE_WAIT: Duration = Duration::from_millis(500);

/// Réglages de la dictée : sa chaîne telle qu'elle sert (écoute et relais,
/// correction, traduction), et ce que la configuration garde à côté
/// (langue, forme du texte, micro).
#[derive(Debug, Clone, PartialEq)]
pub struct DictationSettings {
    /// Écoute ; aucune : la dictée ne peut pas écouter.
    pub listen: Option<Listener>,
    /// Relais de l'écoute, dans l'ordre (aucun derrière un moteur de cet
    /// ordinateur).
    pub relays: Vec<Listener>,
    pub language: Lang,
    pub smart: bool,
    pub correction: Option<Correction>,
    pub translation: Option<Translation>,
    /// `node.name` du micro ; `None` : source par défaut.
    pub mic: Option<String>,
    /// Mots à écrire autrement qu'ils sont reconnus.
    pub words: Vec<Word>,
    /// Ce que le raccourci fait du texte.
    pub output: DictationOutput,
    pub trigger: DictationTrigger,
    /// Profils pris pour l'appui selon l'application active.
    pub per_app: Vec<AppProfile>,
}

/// Un profil de la dictée et les applications où le raccourci le prend.
#[derive(Debug, Clone, PartialEq)]
pub struct AppProfile {
    pub name: String,
    pub apps: Vec<String>,
    pub settings: DictationSettings,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Correction {
    pub pick: Pick,
    pub timeout: Duration,
}

/// Traduction du texte avant qu'il soit écrit.
#[derive(Debug, Clone, PartialEq)]
pub struct Translation {
    pub pick: Pick,
    pub target: Lang,
}

impl DictationSettings {
    /// D'après `chain`, la chaîne de la dictée ([`catalog::chain_of`]).
    pub fn new(cfg: &AppConfig, chain: &Chain) -> Self {
        let d = &cfg.dictation;
        let langs = catalog::langs(cfg, Activity::Dictation);
        let steps = catalog::active(Activity::Dictation, chain, &langs, false);
        let step = |slot| steps.iter().find(|s: &&catalog::Step| s.slot == slot);
        let listen = step(Slot::Listen);
        let listener = |p: &Pick| Listener::of(p, &cfg.services);
        let translation = step(Slot::Translate)
            .zip(langs.target.clone())
            .map(|(s, target)| Translation {
                pick: s.pick.clone(),
                target,
            });
        Self {
            listen: listen.map(|s| listener(&s.pick)),
            relays: listen.map_or_else(Vec::new, |s| s.backups.iter().map(listener).collect()),
            language: d.language.clone(),
            smart: d.smart,
            correction: step(Slot::Correct).map(|s| Correction {
                pick: s.pick.clone(),
                timeout: Duration::from_millis(u64::from(d.correction_timeout_ms)),
            }),
            translation,
            mic: cfg.mic_of(&d.mic),
            words: cfg.words.dictation.clone(),
            output: d.output,
            trigger: d.trigger,
            per_app: Vec::new(),
        }
    }

    /// Qui écoute, et en second pourquoi ce n'est pas le moteur choisi : sans
    /// clé Gemini (`key`), ou son service retiré, le premier relais qui
    /// transcrit un énoncé entier. Sinon, pourquoi personne.
    pub fn listener(&self, key: bool) -> Result<(&Listener, Option<String>), String> {
        let Some(listen) = &self.listen else {
            return Err(tr!("dictation.no_listening_engine_chosen").into());
        };
        let why = match listen {
            Listener::Gemini(_) if !key => i18n::no_gemini_key().to_owned(),
            Listener::Unavailable { why, .. } => why.clone(),
            _ => return Ok((listen, None)),
        };
        match self.relays.iter().find(|r| r.takes_whole()) {
            Some(stand_in) => Ok((stand_in, Some(why))),
            None => Err(why),
        }
    }

    /// Le profil de l'application `app`, s'il y en a un.
    pub fn profile_for(&self, app: &str) -> Option<AppProfile> {
        let takes = |p: &&AppProfile| p.apps.iter().any(|a| a == app);
        self.per_app.iter().find(takes).cloned()
    }

    /// Un moteur demande la clé Gemini : l'écoute, un relais ou la correction,
    /// celle d'un profil comprise (il ne change pas ce qui écoute).
    pub fn uses_gemini(&self) -> bool {
        let listens = |l: &Listener| matches!(l, Listener::Gemini(_));
        self.listen.iter().chain(&self.relays).any(listens)
            || self.corrects_with_gemini()
            || self
                .per_app
                .iter()
                .any(|p| p.settings.corrects_with_gemini())
    }

    fn corrects_with_gemini(&self) -> bool {
        let gemini = |c: &Correction| matches!(c.pick.engine, EngineId::Gemini(_));
        self.correction.as_ref().is_some_and(gemini)
    }

    /// Services dont l'écoute ou un relais envoie la clé.
    pub fn key_services(&self) -> Vec<&str> {
        let listeners = self.listen.iter().chain(&self.relays);
        listeners
            .filter_map(|l| match l {
                Listener::Service(s) if !s.keyless => Some(s.id.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Passer à `next` recharge le moteur d'écoute (le relais qui le
    /// remplace sans clé compris). La langue et la mise en forme n'en sont
    /// pas : chaque appui les lui donne.
    pub fn reloads(&self, next: &Self) -> bool {
        self.listen != next.listen || self.relays != next.relays
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DictationEvent {
    /// Un moteur se charge ; `Ready` ou `Failed` suit.
    Loading,
    /// Moteur prêt pour un appui (`load` : chargement d'un modèle local).
    Ready {
        engine: String,
        load: Duration,
    },
    /// Micro ouvert : parler.
    Listening,
    /// Niveau de la voix (0 à 1) pendant l'appui.
    Level(f32),
    /// Relâché : reconnaissance en cours.
    Transcribing,
    /// Correction en cours.
    Correcting,
    /// Traduction en cours.
    Translating,
    Done(Outcome),
    /// Appui passé sans être écouté : la dictée n'était pas prête.
    Ignored,
    /// Appui qui voulait l'arrêt que le silence venait de faire : rien ne suit.
    AlreadyStopped,
    Notice(String),
    /// Échec d'un appui (le suivant peut réussir), ou moteur indisponible.
    Failed(String),
    /// La dictée a planté : plus rien ne sera écouté.
    Stopped(String),
}

/// Quand un énoncé a été dit : ouverture du micro, puis arrêt demandé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Said {
    pub opened: Instant,
    pub ended: Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// Texte prêt à taper ; vide : rien entendu.
    pub text: String,
    /// Moteur qui a donné le texte.
    pub engine: String,
    /// Durée capturée.
    pub speech: Duration,
    /// Du relâchement au texte (correction comprise).
    pub after_release: Duration,
    pub correction: CorrectionResult,
    pub translation: TranslationResult,
    pub said: Said,
    /// Il manque du son, et pourquoi.
    pub gap: Option<Gap>,
    /// De l'ouverture du micro au premier son reçu.
    pub mic_delay: Option<Duration>,
    /// Ce qu'il faut en faire : rien pour un essai, sinon le réglage de
    /// sortie, l'appui venant du raccourci ([`Dictation::press_to_deliver`]).
    pub deliver: Option<DictationOutput>,
    /// Profil pris pour l'application active, s'il a remplacé les réglages.
    pub profile: Option<String>,
}

/// Pourquoi il manque une partie de ce qui a été dit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    /// Le micro a disparu, ne serait-ce qu'un moment.
    MicLost,
    /// Le moteur n'a pas suivi : le tampon du micro a débordé.
    TooSlow,
}

impl Gap {
    fn of(mic: &CaptureStats, server_lost: bool) -> Option<Self> {
        if server_lost || mic.went_away() {
            Some(Self::MicLost)
        } else {
            (mic.overflow.load(Ordering::Relaxed) > 0).then_some(Self::TooSlow)
        }
    }

    fn told(self) -> &'static str {
        match self {
            Self::MicLost => tr!("dictation.the_microphone_went_away"),
            Self::TooSlow => tr!("subtitles_listening.sound_lost_too_slow"),
        }
    }

    /// Le même, pour la bulle.
    pub fn in_short(self) -> &'static str {
        match self {
            Self::MicLost => tr!("bubble.mic_lost"),
            Self::TooSlow => tr!("bubble.too_slow"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CorrectionResult {
    NotAsked,
    /// Correction appliquée ; `raw` : texte avant correction.
    Applied {
        took: Duration,
        raw: String,
    },
    /// Texte brut gardé, et pourquoi.
    Skipped(Skip),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TranslationResult {
    NotAsked,
    /// Texte traduit ; `original` : texte avant traduction.
    Applied {
        took: Duration,
        original: String,
    },
    /// Texte non traduit gardé, et pourquoi.
    Skipped(String),
}

/// Le texte traduit prend la place de `text` ; sinon celui-ci reste tel quel.
fn translated(
    text: &mut String,
    result: Result<String, String>,
    took: Duration,
) -> TranslationResult {
    match result.map(|t| dictation_text(&t)) {
        Ok(t) if !t.is_empty() => TranslationResult::Applied {
            took,
            original: std::mem::replace(text, t),
        },
        Ok(_) => TranslationResult::Skipped(tr!("dictation.empty_answer").into()),
        Err(why) => TranslationResult::Skipped(why),
    }
}

/// Pourquoi la correction n'a pas servi.
#[derive(Debug, Clone, PartialEq)]
pub enum Skip {
    /// Quota du jour atteint : plus de correction pendant [`QUOTA_PAUSE`].
    Quota,
    /// Réponse écartée : ce n'était pas une correction du texte.
    NotACorrection,
    /// Refus ou absence de réponse ; le message du service.
    Failed(String),
}

impl Skip {
    /// Pour la ligne de commande.
    pub fn text(&self) -> String {
        match self {
            Skip::Quota => tr!("dictation.daily_quota_for_correction_reached").into(),
            Skip::NotACorrection => tr!("dictation.model_answer_discarded_not_a_correction").into(),
            Skip::Failed(e) => e.clone(),
        }
    }
}

/// Dictée dans son propre thread : [`Dictation::press`] à l'appui du
/// raccourci, [`Dictation::release`] au relâchement.
pub struct Dictation {
    tx: mpsc::Sender<Cmd>,
    join: Option<JoinHandle<()>>,
}

impl Dictation {
    /// Charge le moteur puis attend les appuis. `key` :
    /// clé Gemini (sans elle, comme sans le service choisi, le relais sert de
    /// moteur).
    pub fn spawn(
        pw: SharedPw,
        settings: DictationSettings,
        key: Option<String>,
        events: mpsc::Sender<DictationEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("dictation".into())
            .spawn(move || {
                let mut worker = Worker::new(pw, settings, key, events, notify);
                if let Some(message) = crash_of(|| worker.run(&rx)) {
                    worker.send(DictationEvent::Stopped(message));
                }
            })
            .expect("création du thread de dictée");
        Self {
            tx,
            join: Some(join),
        }
    }

    /// Appui dont le texte est seulement rendu.
    pub fn press(&self) {
        self.send_press(false, None);
    }

    /// Appui dont le texte est à taper ([`Outcome::deliver`]), sous
    /// `profile` s'il y en a un.
    pub fn press_to_deliver(&self, profile: Option<AppProfile>) {
        self.send_press(true, profile);
    }

    fn send_press(&self, to_deliver: bool, profile: Option<AppProfile>) {
        let _ = self.tx.send(Cmd::Press(Press::now(to_deliver, profile)));
    }

    pub fn release(&self) {
        let _ = self.tx.send(Cmd::Release);
    }

    /// Le raccourci de nouveau enfoncé sans relâchement vu : il arrête
    /// l'écoute, ou en ouvre une en mains libres.
    pub fn press_again(&self, profile: Option<AppProfile>) {
        let _ = self.tx.send(Cmd::PressAgain(Press::now(true, profile)));
    }

    /// Nouveaux réglages ou nouvelle clé (appliqués après l'appui en cours).
    /// Seuls l'écoute et ses relais ([`DictationSettings::reloads`]), ou la clé
    /// quand Gemini écoute, rechargent le moteur.
    pub fn update(&self, update: Box<Update>) {
        let _ = self.tx.send(Cmd::Update(update));
    }

    /// Un modèle a changé sur le disque : un moteur qui n'avait pas pu se
    /// charger, ou un relais, est réessayé (après l'appui en cours).
    pub fn models_changed(&self) {
        let _ = self.tx.send(Cmd::ModelsChanged);
    }
}

impl Drop for Dictation {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(join) = self.join.take() {
            // Gemini, Cohere ou la correction peuvent tenir le thread plusieurs
            // secondes : on ne l'attend pas au-delà (il finit seul).
            join_within(join, STOP_WAIT);
        }
    }
}

/// Attente de la fin d'un thread, bornée ; au-delà, il est laissé finir seul.
pub(crate) fn join_within(join: JoinHandle<()>, limit: Duration) {
    let deadline = Instant::now() + limit;
    while !join.is_finished() {
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = join.join();
}

/// Moteur principal.
enum Primary {
    Gemini(GeminiStt, mpsc::Receiver<SttEvent>),
    Local(LocalEngine),
    /// Service : l'énoncé entier au relâchement.
    Service(Box<Hosted>),
    /// Aucun moteur utilisable (raison).
    None(String),
}

/// Le micro de la dictée, ouvert. Lâché, même par un plantage, il est rendu :
/// sinon il resterait ouvert, et aucune écoute ne reprendrait.
struct OpenMic {
    pw: SharedPw,
    stats: Arc<CaptureStats>,
}

impl OpenMic {
    fn open(pw: &SharedPw, target: &str, producer: rtrb::Producer<f32>) -> Result<Self, String> {
        let started = lock(pw).start_dictation_mic(target, STT_RATE, producer);
        Ok(Self {
            stats: started.map_err(|e| e.to_string())?,
            pw: pw.clone(),
        })
    }

    /// Rend le micro ; dit s'il en manque du son.
    fn close(self) -> Option<Gap> {
        let server_lost = lock(&self.pw).is_lost();
        Gap::of(&self.stats, server_lost)
    }
}

impl Drop for OpenMic {
    fn drop(&mut self) {
        let _ = lock(&self.pw).stop_dictation_mic();
    }
}

/// Appui en cours.
struct Listening {
    consumer: rtrb::Consumer<f32>,
    /// Rendu à la fin de l'écoute, avant de transcrire.
    mic: Option<OpenMic>,
    opened: Instant,
    first_sound: Option<Duration>,
    /// Énoncé gardé pour un service et les relais (Gemini, service).
    kept: Vec<f32>,
    total: usize,
    peak: f32,
    local: Option<LocalUtterance>,
    /// Gemini a échoué pendant l'appui (connexion).
    gemini_failed: Option<String>,
    /// Traducteur de cet appui, ou pourquoi il n'y en a pas.
    translator: Option<Result<LocalTranslator, String>>,
    released_at: Option<Instant>,
    last_level: Instant,
    to_deliver: bool,
    /// Mains libres : ce qui arrête l'écoute.
    hands_free: Option<HandsFree>,
    /// Profil de cet appui, et les réglages à reprendre après lui.
    profile: Option<String>,
    base: Option<Box<DictationSettings>>,
}

struct Worker {
    pw: SharedPw,
    settings: DictationSettings,
    key: Option<String>,
    events: mpsc::Sender<DictationEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
    primary: Primary,
    /// Relais de l'écoute, chargés au premier échec.
    relays: Relays,
    /// Corrections suspendues jusqu'à cet instant, par modèle : le quota du
    /// jour est celui d'une clé et d'un modèle.
    corrections_paused: HashMap<String, Instant>,
}

impl Worker {
    fn new(
        pw: SharedPw,
        settings: DictationSettings,
        key: Option<String>,
        events: mpsc::Sender<DictationEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            pw,
            settings,
            key,
            events,
            notify,
            primary: Primary::None(String::new()),
            relays: Relays::new(Vec::new()),
            corrections_paused: HashMap::new(),
        }
    }

    fn send(&self, event: DictationEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }

    fn load(&mut self) {
        self.send(DictationEvent::Loading);
        self.relays = Relays::new(self.settings.relays.clone());
        let (listen, why) = match self.settings.listener(self.key.is_some()) {
            Ok((listen, why)) => (listen.clone(), why),
            Err(why) => return self.unavailable(why),
        };
        if let Some(why) = why {
            // Un relais écoute ; les autres restent les siens.
            let name = listen.name();
            let others = self.settings.relays.iter().filter(|r| **r != listen);
            self.relays = Relays::new(others.cloned().collect());
            self.send(DictationEvent::Notice(tr!("dictation.dictating_with")));
        }
        match listen {
            Listener::Gemini(model) => self.load_gemini(model),
            Listener::Local(kind) => match LocalEngine::load(kind) {
                Ok((engine, took)) => {
                    let name = engine.name().to_owned();
                    self.primary = Primary::Local(engine);
                    self.send(DictationEvent::Ready {
                        engine: name,
                        load: took,
                    });
                }
                Err(e) => self.unavailable(e),
            },
            Listener::Service(s) => {
                let engine = s.name.clone();
                self.primary = Primary::Service(Box::new(Hosted::new(s)));
                self.send(DictationEvent::Ready {
                    engine,
                    load: Duration::ZERO,
                });
            }
            Listener::Unavailable { why, .. } => self.unavailable(why),
        }
    }

    fn load_gemini(&mut self, model: String) {
        let Some(key) = self.key.clone() else {
            return self.unavailable(i18n::no_gemini_key().into());
        };
        let config = TranscribeConfig {
            model,
            languages: gemini_languages(&self.settings.language),
            smart: self.settings.smart,
            vocabulary: words::vocabulary(&self.settings.words),
        };
        let (tx, rx) = mpsc::channel();
        let notify = self.notify.clone();
        match GeminiStt::spawn(key, config, Mode::Dictation, tx, notify) {
            Ok(stt) => {
                self.primary = Primary::Gemini(stt, rx);
                self.send(DictationEvent::Ready {
                    engine: "Gemini".into(),
                    load: Duration::ZERO,
                });
            }
            Err(e) => self.unavailable(format!("Gemini{}{e}", crate::i18n::colon())),
        }
    }

    /// Nom du moteur qui écoute.
    fn primary_name(&self) -> String {
        match &self.primary {
            Primary::Gemini(..) => "Gemini".to_owned(),
            Primary::Local(engine) => engine.name().to_owned(),
            Primary::Service(hosted) => hosted.name().to_owned(),
            Primary::None(_) => String::new(),
        }
    }

    /// Vrai si le moteur a été rechargé.
    fn apply_update(&mut self, update: Update) -> bool {
        let Update {
            settings,
            key,
            reread,
        } = update;
        let new_key = key != self.key;
        if new_key {
            self.corrections_paused.clear();
        }
        // La correction relit la clé à chaque texte : seule l'écoute la garde.
        let listens = matches!(settings.listen, Some(Listener::Gemini(_)));
        let reload = self.settings.reloads(&settings) || (new_key && listens);
        self.settings = settings;
        self.key = key;
        // Les mots ne rechargent rien : la session en marche les reçoit.
        if !reload && let Primary::Gemini(stt, _) = &self.primary {
            stt.set_vocabulary(words::vocabulary(&self.settings.words));
        }
        if reload {
            // L'ancien moteur part avant que le nouveau ne charge (mémoire).
            self.primary = Primary::None("rechargement".into());
            self.relays = Relays::new(Vec::new());
            self.load();
        } else if reread {
            // Sans recharger un moteur local.
            if let Primary::Service(hosted) = &mut self.primary {
                hosted.reread_key();
            }
            self.relays.reread_keys();
        }
        reload
    }

    /// Vrai si le moteur a été rechargé.
    fn retry_loading(&mut self) -> bool {
        let unavailable = matches!(self.primary, Primary::None(_));
        if unavailable {
            self.load();
        } else {
            self.relays.forget_failures();
        }
        unavailable
    }

    /// Prend les réglages et les modèles qui attendaient la fin de l'appui.
    /// Vrai si le moteur a été rechargé : du temps a passé.
    fn settle(&mut self, waiting: &mut Waiting) -> bool {
        let mut loaded = false;
        if let Some(update) = waiting.update.take() {
            loaded = self.apply_update(*update);
        }
        if std::mem::take(&mut waiting.models_changed) {
            loaded |= self.retry_loading();
        }
        loaded
    }

    /// Ouvre l'appui qui attendait, ou dit celui qui a été perdu.
    fn open_waiting(&mut self, waiting: &mut Waiting) -> Option<Listening> {
        let (press, lost) = waiting.next(self.settings.trigger, Instant::now());
        if let Some(press) = press {
            let listening = self.press(press)?;
            self.send(DictationEvent::Notice(late_opening(lost).into()));
            return Some(listening);
        }
        // Sans moteur, l'échec vient d'être dit.
        if lost && !matches!(self.primary, Primary::None(_)) {
            self.send(DictationEvent::Ignored);
        }
        None
    }

    fn unavailable(&mut self, reason: String) {
        self.send(DictationEvent::Failed(reason.clone()));
        self.primary = Primary::None(reason);
    }

    fn run(&mut self, rx: &mpsc::Receiver<Cmd>) {
        let mut listening: Option<Listening> = None;
        let mut waiting = Waiting::default();
        self.load();
        waiting.catch_up(rx, self.settings.trigger);
        while !waiting.quit {
            if std::mem::take(&mut waiting.same_stop) {
                self.send(DictationEvent::AlreadyStopped);
            }
            if listening.is_none() {
                if self.settle(&mut waiting) {
                    waiting.catch_up(rx, self.settings.trigger);
                    continue;
                }
                listening = self.open_waiting(&mut waiting);
            }
            let wait = if listening.is_some() { TICK } else { IDLE_TICK };
            // Façon de dicter d'un appui sans profil, hors de celle que porte
            // l'écoute en cours.
            let set_aside = listening.as_ref().and_then(|l| l.base.as_deref());
            let base = waiting.trigger(set_aside.unwrap_or(&self.settings).trigger);
            let hands_free = listening.as_ref().map(|l| l.hands_free.is_some());
            let received = match rx.recv_timeout(wait) {
                Ok(cmd) => waiting.hear(cmd, hands_free, base),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => Some(Cmd::Quit),
            };
            match received {
                Some(Cmd::Press(press)) => match &mut listening {
                    None => listening = self.press(press),
                    // Mains libres : le second appui arrête.
                    Some(l) if l.hands_free.is_some() && l.released_at.is_none() => {
                        l.released_at = Some(Instant::now());
                    }
                    // Reprise aussitôt après le relâchement : le même énoncé
                    // continue.
                    Some(l)
                        if l.hands_free.is_none()
                            && l.released_at.is_some()
                            && l.to_deliver == press.to_deliver =>
                    {
                        l.released_at = None;
                    }
                    // L'autre façon de dicter : après celui-ci.
                    Some(l) if l.released_at.is_some() => waiting.press(press, base),
                    Some(_) => {}
                },
                Some(Cmd::Release) => {
                    if !waiting.release()
                        && let Some(l) = &mut listening
                    {
                        l.released_at.get_or_insert_with(Instant::now);
                    }
                }
                Some(Cmd::Quit) => {
                    // Déjà relâché : le texte de cet appui est encore rendu.
                    if let Some(l) = listening.take_if(|l| l.released_at.is_some()) {
                        self.finish(l);
                    }
                    break;
                }
                Some(cmd) => waiting.keep(cmd),
                None => {}
            }
            if let Some(l) = &mut listening {
                self.pump(l);
                // Mains libres : silence ou durée maximale.
                let now = Instant::now();
                if l.released_at.is_none()
                    && l.hands_free.as_ref().is_some_and(|h| h.over(l.opened, now))
                {
                    l.released_at = Some(now);
                    waiting.stopped_alone = Some(now);
                }
                if l.released_at.is_some_and(|t| t.elapsed() >= RELEASE_TAIL) {
                    let l = listening.take().expect("appui en cours");
                    self.finish(l);
                    // Ce qui est arrivé pendant la reconnaissance.
                    waiting.catch_up(rx, self.settings.trigger);
                }
            } else {
                self.idle_events();
            }
        }
    }

    /// Entre deux appuis : informations de Gemini (connexion fermée…).
    fn idle_events(&self) {
        if let Primary::Gemini(_, rx) = &self.primary {
            for event in rx.try_iter() {
                if let SttEvent::Notice(n) = event {
                    self.send(DictationEvent::Notice(n));
                }
            }
        }
    }

    /// Appui sous le profil de l'application, s'il en a un : les réglages
    /// reviennent après l'énoncé.
    fn press(&mut self, press: Press) -> Option<Listening> {
        let worn = press.profile.map(|p| (p.name, self.wear(p.settings)));
        let profile = worn.as_ref().map(|(name, _)| name.as_str());
        let listening = self.listen_for(press.to_deliver, profile);
        match (listening, worn) {
            (Some(mut l), Some((name, base))) => {
                (l.profile, l.base) = (Some(name), Some(Box::new(base)));
                Some(l)
            }
            (None, Some((_, base))) => {
                self.settings = base;
                None
            }
            (listening, None) => listening,
        }
    }

    /// Prend les réglages d'un profil et rend ceux qu'il remplace. Le moteur
    /// d'écoute et ses relais restent : en charger un autre mangerait le
    /// début de la phrase.
    fn wear(&mut self, mut next: DictationSettings) -> DictationSettings {
        next.listen.clone_from(&self.settings.listen);
        next.relays.clone_from(&self.settings.relays);
        next.per_app.clone_from(&self.settings.per_app);
        std::mem::replace(&mut self.settings, next)
    }

    /// `profile` : celui de l'application, d'où vient la langue.
    fn listen_for(&mut self, to_deliver: bool, profile: Option<&str>) -> Option<Listening> {
        if let Primary::None(reason) = &self.primary {
            self.send(DictationEvent::Failed(reason.clone()));
            return None;
        }
        let target = match mic_or_default(&self.pw, self.settings.mic.clone()) {
            Ok(target) => target,
            Err(e) => {
                self.send(DictationEvent::Failed(e));
                return None;
            }
        };
        let lang = self.settings.language.clone();
        // La connexion s'ouvre pendant que le micro démarre.
        if let Primary::Gemini(stt, rx) = &self.primary {
            rx.try_iter().for_each(drop);
            stt.set_session(gemini_languages(&lang), self.settings.smart);
            stt.begin();
        }
        let (producer, consumer) = rtrb::RingBuffer::new(RING);
        let opened = Instant::now();
        let mic = match OpenMic::open(&self.pw, &target, producer) {
            Ok(mic) => mic,
            Err(e) => {
                if let Primary::Gemini(stt, _) = &self.primary {
                    stt.end();
                }
                self.send(DictationEvent::Failed(tr!("dictation.microphone")));
                return None;
            }
        };
        self.send(DictationEvent::Listening);
        // Le reste se charge une fois le micro ouvert : le son du début est
        // gardé.
        let local = match &self.primary {
            Primary::Local(engine) => match engine.start(&lang) {
                Ok(utterance) => Some(utterance),
                Err(why) => {
                    drop(mic);
                    self.send(DictationEvent::Failed(match profile {
                        Some(profile) if !engine.hears(&lang) => {
                            tr!("dictation.under_profile")
                        }
                        _ => why,
                    }));
                    return None;
                }
            },
            // L'énoncé est gardé, puis envoyé entier au relâchement.
            _ => None,
        };
        let hands_free = (self.settings.trigger == DictationTrigger::HandsFree).then(|| {
            let (hands_free, error) = HandsFree::new();
            if let Some(e) = error {
                self.send(DictationEvent::Notice(e));
            }
            hands_free
        });
        Some(Listening {
            consumer,
            mic: Some(mic),
            opened,
            first_sound: None,
            kept: Vec::new(),
            total: 0,
            peak: 0.0,
            local,
            gemini_failed: None,
            translator: self.translator(),
            released_at: None,
            last_level: opened,
            to_deliver,
            hands_free,
            profile: None,
            base: None,
        })
    }

    /// Le traducteur de cet appui : son modèle se charge pendant qu'on parle,
    /// et rend la carte aussitôt après.
    fn translator(&self) -> Option<Result<LocalTranslator, String>> {
        let translation = self.settings.translation.as_ref()?;
        // Dictée déjà dans la langue d'arrivée : rien à traduire.
        if self.settings.language.same_language(&translation.target) {
            return None;
        }
        Some(if translation.pick.engine == EngineId::HyMt3 {
            LocalTranslator::start(&translation.target)
        } else {
            Err(tr!("dictation.this_model_cant_translate_dictation_yet").into())
        })
    }

    /// Audio reçu depuis le dernier passage → moteur ; niveau → bulle.
    fn pump(&mut self, l: &mut Listening) {
        if let Primary::Gemini(_, rx) = &self.primary {
            for event in rx.try_iter() {
                match event {
                    SttEvent::Failed(e) => l.gemini_failed = Some(e),
                    SttEvent::Notice(n) => self.send(DictationEvent::Notice(n)),
                    _ => {}
                }
            }
        }
        let n = l.consumer.slots();
        if n == 0 {
            return;
        }
        let Ok(chunk) = l.consumer.read_chunk(n) else {
            return;
        };
        let (a, b) = chunk.as_slices();
        let samples = [a, b].concat();
        chunk.commit_all();
        l.first_sound.get_or_insert_with(|| l.opened.elapsed());
        l.total += samples.len();
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        l.peak = l.peak.max(peak);
        if let Some(h) = &mut l.hands_free {
            h.hear(&samples);
        }
        let keep = match (&self.primary, &mut l.local) {
            (_, Some(utterance)) => {
                utterance.push(&samples);
                false
            }
            (Primary::Gemini(stt, _), None) => {
                stt.audio(&samples);
                true
            }
            (Primary::Service(..), None) => true,
            _ => false,
        };
        if keep {
            let room = KEEP_MAX.saturating_sub(l.kept.len());
            l.kept
                .extend_from_slice(&samples[..samples.len().min(room)]);
        }
        if l.last_level.elapsed() >= LEVEL_EVERY {
            l.last_level = Instant::now();
            self.send(DictationEvent::Level(level(&samples)));
        }
    }

    /// Fin de l'énoncé, puis retour aux réglages qu'un profil remplaçait.
    fn finish(&mut self, mut l: Listening) {
        let base = l.base.take();
        self.deliver(l);
        if let Some(base) = base {
            self.settings = *base;
        }
    }

    fn deliver(&mut self, mut l: Listening) {
        let gap = l.mic.take().and_then(OpenMic::close);
        self.pump(&mut l);
        let released = l.released_at.unwrap_or_else(Instant::now);
        self.send(DictationEvent::Transcribing);
        let silent = l.peak < SILENT_PEAK;
        let lang = self.settings.language.clone();
        let got = match (&self.primary, l.local.take()) {
            (Primary::Local(engine), Some(utterance)) => {
                let text = if silent {
                    Ok(String::new())
                } else {
                    utterance.finish()
                };
                Ok((text, engine.name().to_owned()))
            }
            (Primary::Gemini(stt, rx), _) => {
                stt.end();
                // Échec déjà connu (connexion refusée pendant l'appui) : rien à attendre.
                let gemini = match l.gemini_failed.take() {
                    Some(e) => Err(e),
                    None => wait_gemini(rx, |n| self.send(DictationEvent::Notice(n))),
                };
                match gemini {
                    Ok(text) => Ok((Ok(text), "Gemini".to_owned())),
                    Err(_) if silent => Ok((Ok(String::new()), "Gemini".to_owned())),
                    Err(e) => Err(e),
                }
            }
            // Rien d'audible : rien n'est envoyé.
            (Primary::Service(hosted), _) if silent => {
                Ok((Ok(String::new()), hosted.name().to_owned()))
            }
            (Primary::Service(hosted), _) => {
                let name = hosted.name().to_owned();
                match hosted.transcribe(&l.kept, &lang) {
                    Ok(text) => Ok((Ok(text), name)),
                    Err(e) => Err(format!("{name}{}{e}", crate::i18n::colon())),
                }
            }
            _ => Ok((Err(tr!("dictation.no_engine").to_owned()), String::new())),
        };
        let (result, engine) = match got {
            Ok(got) => got,
            Err(error) => self.relay(&error, &l.kept, &lang),
        };
        let mut text = match result {
            Ok(text) => dictation_text(&text),
            Err(e) => {
                self.send(DictationEvent::Failed(e));
                return;
            }
        };
        let correction = self.correct(&mut text);
        // La liste de l'utilisateur a le dernier mot, avant la traduction.
        text = words::replace(&text, &self.settings.words);
        let translation = self.translate(&mut text, l.translator.take());
        if let Some(gap) = gap {
            self.send(DictationEvent::Notice(gap.told().into()));
        }
        self.send(DictationEvent::Done(Outcome {
            text,
            engine,
            speech: Duration::from_secs_f64(l.total as f64 / f64::from(STT_RATE)),
            after_release: released.elapsed(),
            correction,
            translation,
            said: Said {
                opened: l.opened,
                ended: released,
            },
            gap,
            mic_delay: l.first_sound,
            deliver: l.to_deliver.then_some(self.settings.output),
            profile: l.profile.take(),
        }));
    }

    /// L'écoute a échoué : ses relais, dans l'ordre, transcrivent l'énoncé
    /// gardé ; le premier qui rend un texte l'écrit.
    fn relay(
        &mut self,
        error: &str,
        kept: &[f32],
        lang: &Lang,
    ) -> (Result<String, String>, String) {
        let (events, notify) = (self.events.clone(), self.notify.clone());
        let notice = |n| {
            let _ = events.send(DictationEvent::Notice(n));
            notify();
        };
        match self.relays.take_over(error, kept, lang, notice) {
            Ok((text, by)) => (Ok(text), by),
            Err(why) => (Err(why), self.primary_name()),
        }
    }

    fn correct(&mut self, text: &mut String) -> CorrectionResult {
        let (Some(correction), Some(key)) = (&self.settings.correction, &self.key) else {
            return CorrectionResult::NotAsked;
        };
        if text.is_empty() {
            return CorrectionResult::NotAsked;
        }
        let (timeout, key) = (correction.timeout, key.clone());
        let model = match self.corrector(&correction.pick) {
            Ok(model) => model,
            Err(skip) => return CorrectionResult::Skipped(skip),
        };
        self.send(DictationEvent::Correcting);
        let t = Instant::now();
        let vocabulary = words::vocabulary(&self.settings.words);
        let lang = self.settings.language.as_str();
        let corrected = text::correct(&key, &model, text, lang, timeout, &vocabulary);
        // Le quota du jour est celui du modèle : l'assistant montre ce compte.
        count_call(&model);
        match corrected {
            Ok(fixed) if text::plausible(text, &fixed) => {
                let raw = std::mem::replace(text, dictation_text(&fixed));
                CorrectionResult::Applied {
                    took: t.elapsed(),
                    raw,
                }
            }
            Ok(_) => CorrectionResult::Skipped(Skip::NotACorrection),
            Err(e) if e.daily_quota() => {
                let until = Instant::now() + QUOTA_PAUSE;
                self.corrections_paused.insert(model, until);
                CorrectionResult::Skipped(Skip::Quota)
            }
            Err(e) => CorrectionResult::Skipped(Skip::Failed(e.to_string())),
        }
    }

    /// Le modèle de `pick`, s'il peut corriger maintenant.
    fn corrector(&self, pick: &Pick) -> Result<String, Skip> {
        let (EngineId::Gemini(GeminiFamily::Text), Some(model)) = (&pick.engine, &pick.model)
        else {
            let why = tr!("dictation.this_model_cant_correct_dictation_yet");
            return Err(Skip::Failed(why.into()));
        };
        match self.corrections_paused.get(model) {
            Some(until) if Instant::now() < *until => Err(Skip::Quota),
            _ => Ok(model.clone()),
        }
    }

    /// Traduit le texte phrase par phrase : tout, ou rien.
    fn translate(
        &mut self,
        text: &mut String,
        translator: Option<Result<LocalTranslator, String>>,
    ) -> TranslationResult {
        let (Some(translator), Some(translation)) = (translator, &self.settings.translation) else {
            return TranslationResult::NotAsked;
        };
        if text.is_empty() {
            return TranslationResult::NotAsked;
        }
        let target = translation.target.clone();
        self.send(DictationEvent::Translating);
        let t = Instant::now();
        let result = translator.and_then(|translator| {
            let pieces = pieces(text);
            let wait = TRANSLATE_WAIT + TRANSLATE_PIECE_WAIT * pieces.len() as u32;
            translator
                .translate_all(pieces, wait, || false, |_, _| {})
                .whole(&target)
        });
        translated(text, result, t.elapsed())
    }
}

/// Ce que dit un appui ouvert en retard : il a perdu son début, et `lost`, un
/// autre avant lui n'a pas été écouté du tout, la plus grave des deux pertes.
fn late_opening(lost: bool) -> &'static str {
    if lost {
        tr!("dictation.press_ignored")
    } else {
        tr!("dictation.start_of_the_press_lost_the")
    }
}

/// Texte (ou échec) de l'énoncé que Gemini termine ; ce qu'il dit avant passe
/// par `notice`.
fn wait_gemini(rx: &mpsc::Receiver<SttEvent>, notice: impl Fn(String)) -> Result<String, String> {
    let deadline = Instant::now() + GEMINI_WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(SttEvent::Final { text, .. }) => return Ok(text),
            Ok(SttEvent::Failed(e)) => return Err(e),
            Ok(SttEvent::Notice(n)) => notice(n),
            Ok(_) => {}
            Err(_) => {
                return Err(tr!("dictation.gemini_no_answer").into());
            }
        }
    }
}

/// Niveau affiché (0 à 1) : −55 dBFS → 0, −10 dBFS → 1.
pub(crate) fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    let db = 10.0 * mean.max(1e-12).log10();
    ((db + 55.0) / 45.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::AtomicUsize;

    use voxbridge_audio_pw::{AudioError, PwThread};
    use voxbridge_core::config::LocalAsr;

    use super::listeners::ServiceListener;
    use super::*;
    use crate::services::http::testing::{http, serve};

    /// Un service qui écoute à `url`, sans clé.
    fn service(model: &str, url: &str) -> Listener {
        Listener::Service(ServiceListener {
            id: model.into(),
            keyless: true,
            address: url.into(),
            model: model.into(),
            name: format!("{model} · Essai"),
        })
    }

    /// Sans clé, c'est un relais qui écoute, et ses langues qui comptent.
    #[test]
    fn a_relay_listens_without_the_key() {
        let cfg = AppConfig::default();
        let mut settings = DictationSettings::new(&cfg, &Chain::default());
        let gemini = Listener::Gemini("g".into());
        let cohere = Listener::Local(LocalAsr::Cohere);
        settings.listen = Some(gemini.clone());
        settings.relays = vec![gemini.clone(), cohere.clone()];
        assert_eq!(settings.listener(true), Ok((&gemini, None)));
        let (listen, why) = settings.listener(false).unwrap();
        assert!(*listen == cohere && why.is_some());
        // Son service retiré : pareil, même avec la clé.
        settings.listen = Some(Listener::Unavailable {
            name: "essai".into(),
            why: "retiré".into(),
        });
        let (listen, why) = settings.listener(true).unwrap();
        assert_eq!((listen, why.as_deref()), (&cohere, Some("retiré")));
        settings.relays.clear();
        assert_eq!(settings.listener(true), Err("retiré".into()));
        settings.listen = Some(gemini);
        assert!(settings.listener(false).is_err());
        settings.listen = None;
        assert!(settings.listener(true).is_err());
    }

    /// Ce qu'un service entend.
    fn text(text: &str) -> Vec<u8> {
        let body = format!(r#"{{"text": "{text}"}}"#);
        http("200 OK", "Content-Type: application/json\r\n", body)
    }

    /// Un service en panne.
    fn down() -> Vec<u8> {
        let body = r#"{"error": {"message": "surchargé"}}"#;
        let json = "Content-Type: application/json\r\n";
        http("500 Internal Server Error", json, body)
    }

    /// Dictée en français par ces moteurs, le premier et ses relais.
    fn settings(listeners: Vec<Listener>) -> DictationSettings {
        let mut listeners = listeners.into_iter();
        DictationSettings {
            listen: listeners.next(),
            relays: listeners.collect(),
            language: Lang::new("fr"),
            smart: true,
            correction: None,
            translation: None,
            mic: Some("micro".into()),
            words: Vec::new(),
            output: DictationOutput::Type,
            trigger: DictationTrigger::Hold,
            per_app: Vec::new(),
        }
    }

    /// Dictée sans aucun son de l'ordinateur : ouvrir le micro échoue.
    fn worker(settings: DictationSettings) -> (Worker, mpsc::Receiver<DictationEvent>) {
        let (events, rx) = mpsc::channel();
        let pw = Arc::new(std::sync::Mutex::new(PwThread::lost()));
        let worker = Worker::new(pw, settings, None, events, Arc::new(|| {}));
        (worker, rx)
    }

    /// Son d'un appui relâché, en échantillons.
    const SPOKEN: usize = STT_RATE as usize / 2;

    /// Appui relâché, au son de cette force.
    fn spoken(amplitude: f32) -> Listening {
        let (mut producer, consumer) = rtrb::RingBuffer::new(RING);
        for _ in 0..SPOKEN {
            producer.push(amplitude).unwrap();
        }
        let now = Instant::now();
        Listening {
            consumer,
            mic: None,
            opened: now,
            first_sound: None,
            kept: Vec::new(),
            total: 0,
            peak: 0.0,
            local: None,
            gemini_failed: None,
            translator: None,
            released_at: Some(now),
            last_level: now + Duration::from_secs(60),
            to_deliver: true,
            hands_free: None,
            profile: None,
            base: None,
        }
    }

    /// Le seul texte rendu.
    fn outcome(rx: &mpsc::Receiver<DictationEvent>) -> Outcome {
        let mut texts = rx.try_iter().filter_map(|event| match event {
            DictationEvent::Done(outcome) => Some(outcome),
            _ => None,
        });
        let outcome = texts.next().expect("aucun texte");
        assert!(texts.next().is_none(), "un seul texte");
        outcome
    }

    /// L'énoncé entier part au service ; son texte, les mots de la liste
    /// remplacés, sort comme le profil de l'application le veut. Les réglages
    /// d'avant reviennent ensuite.
    #[test]
    fn a_dictation_is_written_as_its_profile_asks() {
        let (url, sent) = serve(vec![text(r"bonjour ibiki\n à tous ")]);
        let before = settings(vec![service("whisper", &url)]);
        let (mut worker, rx) = worker(before.clone());
        worker.load();
        let ready = DictationEvent::Ready {
            engine: "whisper · Essai".into(),
            load: Duration::ZERO,
        };
        assert_eq!(rx.try_iter().last(), Some(ready));
        let mut mail = settings(Vec::new());
        mail.output = DictationOutput::Copy;
        mail.words = vec![Word {
            from: "ibiki".into(),
            to: "Hibiki".into(),
        }];
        let base = worker.wear(mail);
        assert_eq!(worker.settings.listen, before.listen);
        worker.finish(Listening {
            profile: Some("Mail".into()),
            base: Some(Box::new(base)),
            ..spoken(0.1)
        });
        assert_eq!(rx.try_recv(), Ok(DictationEvent::Transcribing));
        let done = outcome(&rx);
        assert_eq!(done.text, "bonjour Hibiki à tous");
        assert_eq!(done.engine, "whisper · Essai");
        assert_eq!(done.speech, Duration::from_millis(500));
        assert_eq!(done.deliver, Some(DictationOutput::Copy));
        assert_eq!(done.profile.as_deref(), Some("Mail"));
        assert!(done.gap.is_none() && done.mic_delay.is_some());
        assert_eq!(worker.settings, before);
        let sent = sent.recv().unwrap();
        assert!(sent.body.len() > 2 * SPOKEN, "{}", sent.body.len());
    }

    /// Rien d'audible n'est envoyé ; un essai de la page n'est remis nulle
    /// part.
    #[test]
    fn a_silent_press_is_sent_to_nobody() {
        let (url, sent) = serve(vec![text("inventé")]);
        let (mut worker, rx) = worker(settings(vec![service("whisper", &url)]));
        worker.load();
        worker.finish(Listening {
            to_deliver: false,
            ..spoken(SILENT_PEAK / 2.0)
        });
        let done = outcome(&rx);
        assert_eq!((done.text.as_str(), done.deliver), ("", None));
        assert_eq!(done.engine, "whisper · Essai");
        assert!(sent.try_recv().is_err());
    }

    /// Un service en panne : son relais écrit le texte, et c'est dit ; sans
    /// relais, la panne est dite et rien n'est écrit.
    #[test]
    fn a_service_that_fails_is_relayed_or_told() {
        let (broken, _sent) = serve(vec![down(), down()]);
        let (url, _heard) = serve(vec![text("relayé")]);
        let listeners = vec![service("whisper", &broken), service("canary", &url)];
        let (mut worker, rx) = worker(settings(listeners));
        worker.load();
        worker.finish(spoken(0.1));
        let events: Vec<_> = rx.try_iter().skip(2).collect();
        assert!(
            matches!(&events[..], [
                DictationEvent::Transcribing,
                DictationEvent::Notice(relayed),
                DictationEvent::Done(done),
            ] if relayed.contains("canary") && done.text == "relayé"
                && done.engine == i18n::as_relay("canary · Essai")),
            "{events:?}"
        );
        worker.relays = Relays::new(Vec::new());
        worker.finish(spoken(0.1));
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            matches!(&events[..], [DictationEvent::Transcribing, DictationEvent::Failed(why)]
                if why.starts_with("whisper · Essai") && why.contains("surchargé")),
            "{events:?}"
        );
    }

    /// Micro parti en route : dit avant le texte, qui n'est pas entier.
    #[test]
    fn a_microphone_lost_on_the_way_is_told_with_the_text() {
        let (url, _sent) = serve(vec![text("bonjour")]);
        let (mut worker, rx) = worker(settings(vec![service("whisper", &url)]));
        worker.load();
        let mic = OpenMic {
            pw: worker.pw.clone(),
            stats: Arc::default(),
        };
        worker.finish(Listening {
            mic: Some(mic),
            ..spoken(0.1)
        });
        let events: Vec<_> = rx.try_iter().skip(3).collect();
        assert!(
            matches!(&events[..], [DictationEvent::Notice(gone), DictationEvent::Done(done)]
                if gone == tr!("dictation.the_microphone_went_away") && done.gap == Some(Gap::MicLost)),
            "{events:?}"
        );
    }

    /// Sans clé Gemini, le premier relais qui transcrit un énoncé entier
    /// écoute à sa place, et les autres le relaient ; sans relais, la clé
    /// manque.
    #[test]
    fn without_a_key_a_relay_stands_in_for_gemini() {
        let (broken, _sent) = serve(vec![down()]);
        let (url, _heard) = serve(vec![text("relayé")]);
        let gemini = Listener::Gemini("gemini-a".into());
        let mut listeners = vec![gemini.clone(), gemini.clone()];
        listeners.extend([service("whisper", &broken), service("canary", &url)]);
        let (mut worker, rx) = self::worker(settings(listeners));
        worker.load();
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            matches!(&events[..], [
                DictationEvent::Loading,
                DictationEvent::Notice(instead),
                DictationEvent::Ready { engine, .. },
            ] if instead.contains("whisper") && engine == "whisper · Essai"),
            "{events:?}"
        );
        worker.finish(spoken(0.1));
        assert_eq!(outcome(&rx).text, "relayé");
        let (mut worker, rx) = self::worker(settings(vec![gemini]));
        worker.load();
        let no_key = DictationEvent::Failed(i18n::no_gemini_key().into());
        assert_eq!(rx.try_iter().last(), Some(no_key));
    }

    /// La fenêtre « Retirer » le promet : les relais prennent la suite du
    /// service retiré. Sans relais, il faut choisir un autre moteur.
    #[test]
    fn a_relay_stands_in_for_a_removed_service() {
        let (url, _sent) = serve(vec![text("relayé")]);
        let gone = Listener::Unavailable {
            name: "canary".into(),
            why: "service retiré".into(),
        };
        let (mut worker, rx) = worker(settings(vec![gone.clone(), service("whisper", &url)]));
        worker.load();
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            matches!(&events[..], [
                DictationEvent::Loading,
                DictationEvent::Notice(instead),
                DictationEvent::Ready { engine, .. },
            ] if instead.contains("service retiré")
                && instead.contains("whisper")
                && engine == "whisper · Essai"),
            "{events:?}"
        );
        worker.finish(spoken(0.1));
        assert_eq!(outcome(&rx).text, "relayé");
        let (mut worker, rx) = self::worker(settings(vec![gone]));
        worker.load();
        let removed = DictationEvent::Failed("service retiré".into());
        assert_eq!(rx.try_iter().last(), Some(removed));
    }

    /// Un texte sans traduction possible reste tel quel, et c'est dit ; déjà
    /// dans la langue d'arrivée, il n'y a rien à traduire.
    #[test]
    fn a_text_that_cannot_be_translated_is_kept() {
        let (url, _sent) = serve(vec![text("bonjour")]);
        let mut settings = settings(vec![service("whisper", &url)]);
        let into = |lang| {
            Some(Translation {
                pick: Pick::engine(EngineId::Nemotron),
                target: Lang::new(lang),
            })
        };
        settings.translation = into("en");
        let (mut worker, rx) = worker(settings);
        worker.load();
        let translator = worker.translator();
        worker.finish(Listening {
            translator,
            ..spoken(0.1)
        });
        let done = outcome(&rx);
        assert_eq!(done.text, "bonjour");
        let why = tr!("dictation.this_model_cant_translate_dictation_yet");
        assert_eq!(done.translation, TranslationResult::Skipped(why.into()));
        worker.settings.translation = into("fr");
        assert!(worker.translator().is_none());
        // Rien d'entendu : rien à traduire non plus.
        let nothing = worker.translate(&mut String::new(), Some(Err(why.into())));
        assert_eq!(nothing, TranslationResult::NotAsked);
    }

    /// Le quota du jour atteint suspend ce modèle, pas les autres ; un moteur
    /// qui ne corrige pas le dit.
    #[test]
    fn a_model_out_of_quota_does_not_correct_for_a_while() {
        let (mut worker, _rx) = worker(settings(Vec::new()));
        let gemini = |model| Pick::gemini(GeminiFamily::Text, model);
        let later = Instant::now() + QUOTA_PAUSE;
        worker.corrections_paused.insert("a".into(), later);
        worker.corrections_paused.insert("b".into(), Instant::now());
        assert_eq!(worker.corrector(&gemini("a")), Err(Skip::Quota));
        assert_eq!(worker.corrector(&gemini("b")).as_deref(), Ok("b"));
        let other = worker.corrector(&Pick::engine(EngineId::Cohere));
        assert!(matches!(other, Err(Skip::Failed(_))), "{other:?}");
        // Sans clé, rien n'est corrigé, ni dit.
        worker.settings.correction = Some(Correction {
            pick: gemini("b"),
            timeout: Duration::ZERO,
        });
        let nothing = worker.correct(&mut "bonjour".into());
        assert_eq!(nothing, CorrectionResult::NotAsked);
    }

    /// Ce qui arrive pendant un chargement : l'appui tenu ouvre le micro
    /// ensuite, l'appui relâché est dit perdu, les réglages sont pris avant.
    #[test]
    fn what_comes_while_loading_is_done_after() {
        let told = |settings: DictationSettings, cmds: Vec<Cmd>| {
            let (mut worker, rx) = worker(settings);
            let (tx, commands) = mpsc::channel();
            cmds.into_iter().for_each(|cmd| tx.send(cmd).unwrap());
            drop(tx);
            worker.run(&commands);
            rx.try_iter().collect::<Vec<_>>()
        };
        let press = || Cmd::Press(Press::now(true, None));
        let e = AudioError::Lost;
        let no_sound = tr!("dictation.microphone");
        // Aucune adresse n'est appelée : le micro ne s'ouvre pas.
        let ready = settings(vec![service("whisper", "http://127.0.0.1:9")]);
        let events = told(ready.clone(), vec![press()]);
        assert!(
            matches!(&events[..], [_, DictationEvent::Ready { .. }, DictationEvent::Failed(why)]
                if *why == no_sound),
            "{events:?}"
        );
        let events = told(ready.clone(), vec![press(), Cmd::Release]);
        assert_eq!(events.last(), Some(&DictationEvent::Ignored));
        assert_eq!(told(ready.clone(), Vec::new()).len(), 2);
        let update = Cmd::Update(Box::new(Update {
            settings: ready,
            key: None,
            reread: false,
        }));
        let nothing = tr!("dictation.no_listening_engine_chosen");
        let events = told(settings(Vec::new()), vec![press(), Cmd::Release, update]);
        assert!(
            matches!(&events[..], [
                DictationEvent::Loading,
                DictationEvent::Failed(why),
                DictationEvent::Loading,
                DictationEvent::Ready { .. },
                DictationEvent::Ignored,
            ] if why == nothing),
            "{events:?}"
        );
    }

    /// Un appui passé pendant qu'un modèle arrivé se recharge en vain ne redit
    /// pas l'échec.
    #[test]
    fn a_press_during_a_second_load_is_not_a_new_one() {
        let (events, rx) = mpsc::channel();
        let (tx, commands) = mpsc::channel();
        tx.send(Cmd::ModelsChanged).unwrap();
        // Au troisième événement, le second chargement commence.
        let (tx, told) = (std::sync::Mutex::new(Some(tx)), AtomicUsize::new(0));
        let notify = move || {
            if told.fetch_add(1, Ordering::Relaxed) == 2 {
                let tx = tx.lock().unwrap().take().unwrap();
                for cmd in [Cmd::Press(Press::now(true, None)), Cmd::Release] {
                    tx.send(cmd).unwrap();
                }
            }
        };
        let pw = Arc::new(std::sync::Mutex::new(PwThread::lost()));
        Worker::new(pw, settings(Vec::new()), None, events, Arc::new(notify)).run(&commands);
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            matches!(
                &events[..],
                [
                    DictationEvent::Loading,
                    DictationEvent::Failed(_),
                    DictationEvent::Loading,
                    DictationEvent::Failed(_),
                ]
            ),
            "{events:?}"
        );
    }

    /// Seul ce qui écoute recharge le moteur ; un modèle arrivé fait réessayer
    /// celui qui n'avait pas pu se charger.
    #[test]
    fn only_what_listens_reloads_the_engine() {
        let whisper = |model| service(model, "http://127.0.0.1:9");
        let (mut worker, rx) = worker(settings(Vec::new()));
        worker.load();
        assert!(worker.retry_loading());
        let mut next = settings(vec![whisper("whisper")]);
        let mut take = |settings: &DictationSettings, key: Option<&str>| {
            worker.apply_update(Update {
                settings: settings.clone(),
                key: key.map(str::to_owned),
                reread: true,
            })
        };
        assert!(take(&next, None));
        next.output = DictationOutput::Copy;
        assert!(!take(&next, None));
        next.language = Lang::new("de-DE");
        next.smart = !next.smart;
        assert!(!take(&next, None));
        next.relays = vec![whisper("canary")];
        assert!(take(&next, None));
        // La clé Gemini ne sert pas à ce service.
        assert!(!take(&next, Some("clé")));
        assert_eq!(worker.key, Some("clé".to_owned()));
        assert_eq!(worker.settings, next);
        assert!(!worker.retry_loading());
        assert_eq!(worker.primary_name(), "whisper · Essai");
        let loads = rx.try_iter().filter(|e| *e == DictationEvent::Loading);
        assert_eq!(loads.count(), 4);
    }

    /// Le micro ne s'ouvre pas sous le profil d'une application : les réglages
    /// d'avant reviennent.
    #[test]
    fn a_press_that_cannot_listen_gives_the_settings_back() {
        let before = settings(vec![service("whisper", "http://127.0.0.1:9")]);
        let (mut worker, rx) = worker(before.clone());
        worker.load();
        let mut mail = before.clone();
        mail.output = DictationOutput::Copy;
        let profile = AppProfile {
            name: "Mail".into(),
            apps: Vec::new(),
            settings: mail,
        };
        assert!(worker.press(Press::now(true, Some(profile))).is_none());
        let last = rx.try_iter().last();
        assert!(matches!(last, Some(DictationEvent::Failed(_))), "{last:?}");
        assert_eq!(worker.settings, before);
    }

    /// Gemini rend un texte, une erreur, ou s'arrête sans rien dire ; son avis
    /// (« liste de mots refusée ») passe, une fois.
    #[test]
    fn gemini_is_waited_for_until_it_answers_or_stops() {
        let answer = |event: Option<SttEvent>| {
            let (tx, rx) = mpsc::channel();
            tx.send(SttEvent::Notice("connexion".into())).unwrap();
            event.into_iter().for_each(|e| tx.send(e).unwrap());
            drop(tx);
            let said = RefCell::new(Vec::new());
            let answer = wait_gemini(&rx, |n| said.borrow_mut().push(n));
            assert_eq!(said.take(), ["connexion"]);
            answer
        };
        let done = SttEvent::Final {
            id: 0,
            text: "bonjour".into(),
            start: None,
            end: None,
            provisional: false,
        };
        assert_eq!(answer(Some(done)), Ok("bonjour".into()));
        let failed = SttEvent::Failed("refusé".into());
        assert_eq!(answer(Some(failed)), Err("refusé".into()));
        let nothing = tr!("dictation.gemini_no_answer").to_owned();
        assert_eq!(answer(None), Err(nothing));
    }

    /// Sans micro à elle, la dictée écoute celui des Réglages.
    #[test]
    fn dictation_follows_the_common_microphone() {
        let mut cfg = AppConfig::default();
        cfg.audio.mic = Some("commun".into());
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
        assert_eq!(
            DictationSettings::new(&cfg, &chain).mic.as_deref(),
            Some("commun")
        );
        cfg.dictation.mic = Some("casque".into());
        assert_eq!(
            DictationSettings::new(&cfg, &chain).mic.as_deref(),
            Some("casque")
        );
    }

    /// L'application dit le profil ; un profil qui corrige avec Gemini fait
    /// demander la clé.
    #[test]
    fn an_application_picks_its_profile() {
        let cfg = AppConfig::default();
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
        let mut settings = DictationSettings::new(&cfg, &chain);
        settings.listen = None;
        settings.relays.clear();
        settings.correction = None;
        assert!(!settings.uses_gemini());
        let mut mail = settings.clone();
        // L'écoute reste celle de la page.
        mail.listen = Some(Listener::Gemini("m".into()));
        settings.per_app = vec![AppProfile {
            name: "Mail".into(),
            apps: vec!["thunderbird".into()],
            settings: mail,
        }];
        assert!(!settings.uses_gemini());
        settings.per_app[0].settings.correction = Some(Correction {
            pick: Pick::gemini(GeminiFamily::Text, "m"),
            timeout: Duration::ZERO,
        });
        let picked = settings.profile_for("thunderbird");
        assert_eq!(picked.map(|p| p.name).as_deref(), Some("Mail"));
        assert!(settings.profile_for("code").is_none());
        assert!(settings.uses_gemini());
    }

    #[test]
    fn a_translation_replaces_the_text_or_leaves_it() {
        let took = Duration::from_millis(200);
        let after = |result: Result<&str, &str>| {
            let mut text = String::from("Bonjour.");
            let result = result.map(str::to_owned).map_err(str::to_owned);
            let outcome = translated(&mut text, result, took);
            (text, outcome)
        };
        // Comme tout texte dicté, sans retour à la ligne (il validerait un
        // message).
        assert_eq!(
            after(Ok("Hello.\n")),
            (
                "Hello.".into(),
                TranslationResult::Applied {
                    took,
                    original: "Bonjour.".into()
                }
            )
        );
        assert_eq!(
            after(Err("carte pleine")),
            (
                "Bonjour.".into(),
                TranslationResult::Skipped("carte pleine".into())
            )
        );
        let (text, outcome) = after(Ok("  "));
        assert_eq!(text, "Bonjour.");
        assert!(matches!(outcome, TranslationResult::Skipped(_)));
    }

    /// Une dictée qui plante pendant l'écoute rend le micro : la suivante
    /// écoute. Demande une source `faux_micro`.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn a_crash_gives_the_microphone_back() {
        let pw: SharedPw = Arc::new(std::sync::Mutex::new(PwThread::spawn().unwrap()));
        let settings = DictationSettings {
            mic: Some("faux_micro".into()),
            ..settings(vec![service("m", "http://127.0.0.1:9")])
        };
        // Plante à l'annonce suivante une fois `armed`.
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let press = |armed: &Arc<std::sync::atomic::AtomicBool>| {
            let (tx, rx) = mpsc::channel();
            let bomb = armed.clone();
            let notify = move || assert!(!bomb.swap(false, Ordering::SeqCst), "essai");
            let dictation =
                Dictation::spawn(pw.clone(), settings.clone(), None, tx, Arc::new(notify));
            let wait = |wanted: fn(&DictationEvent) -> bool| {
                std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(5)).ok()).find(wanted)
            };
            assert!(wait(|e| matches!(e, DictationEvent::Ready { .. })).is_some());
            dictation.press();
            let opened =
                wait(|e| matches!(e, DictationEvent::Listening | DictationEvent::Failed(_)));
            (dictation, opened, rx)
        };
        let (dictation, opened, rx) = press(&armed);
        assert_eq!(opened, Some(DictationEvent::Listening));
        armed.store(true, Ordering::SeqCst);
        assert!(rx.iter().any(|e| matches!(e, DictationEvent::Stopped(_))));
        drop(dictation);
        // Rendu aussi au relâchement : la troisième écoute.
        for _ in 0..2 {
            let (dictation, opened, rx) = press(&armed);
            assert_eq!(opened, Some(DictationEvent::Listening));
            dictation.release();
            assert!(rx.iter().any(|e| matches!(e, DictationEvent::Done(_))));
        }
    }

    /// Relâché un instant, le même énoncé continue ; en mains libres, c'est le
    /// second appui qui l'arrête. Demande une source `faux_micro`.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn a_sentence_ends_when_the_shortcut_says_so() {
        let pw = Arc::new(std::sync::Mutex::new(PwThread::spawn().unwrap()));
        let mut settings = DictationSettings {
            mic: Some("faux_micro".into()),
            ..settings(vec![service("m", "http://127.0.0.1:9")])
        };
        let (tx, rx) = mpsc::channel();
        let dictation = Dictation::spawn(pw, settings.clone(), None, tx, Arc::new(|| {}));
        let next = |wanted: fn(&DictationEvent) -> bool| {
            std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(5)).ok())
                .find(wanted)
                .expect("rien n'est venu")
        };
        let listens = |e: &DictationEvent| matches!(e, DictationEvent::Listening);
        let ends = |e: &DictationEvent| matches!(e, DictationEvent::Done(_));
        // L'écoute continue pendant ce temps.
        let goes_on = || {
            std::thread::sleep(RELEASE_TAIL * 3);
            assert!(!rx.try_iter().any(|e| ends(&e)));
        };
        dictation.press();
        next(listens);
        dictation.release();
        dictation.press();
        goes_on();
        dictation.release();
        next(ends);
        settings.trigger = DictationTrigger::HandsFree;
        dictation.update(Box::new(Update {
            settings,
            key: None,
            reread: false,
        }));
        dictation.press();
        next(listens);
        dictation.release();
        goes_on();
        dictation.press();
        next(ends);
    }

    /// Une phrase entière perdue passe avant le début perdu d'une autre.
    #[test]
    fn the_worst_loss_is_the_one_told() {
        assert_eq!(late_opening(true), tr!("dictation.press_ignored"));
        assert_eq!(
            late_opening(false),
            tr!("dictation.start_of_the_press_lost_the")
        );
    }

    /// Un moteur en retard perd du son ; un micro revenu pendant l'appui a
    /// manqué un moment, lui aussi, et se dit d'abord.
    #[test]
    fn missing_sound_has_its_reason() {
        let mic = CaptureStats::default();
        assert_eq!(Gap::of(&mic, false), None);
        assert_eq!(Gap::of(&mic, true), Some(Gap::MicLost));
        mic.overflow.store(320, Ordering::Relaxed);
        assert_eq!(Gap::of(&mic, false), Some(Gap::TooSlow));
        mic.replugs.store(1, Ordering::Relaxed);
        assert_eq!(Gap::of(&mic, false), Some(Gap::MicLost));
        mic.replugs.store(0, Ordering::Relaxed);
        mic.unplugged.store(true, Ordering::Relaxed);
        assert_eq!(Gap::of(&mic, false), Some(Gap::MicLost));
    }

    #[test]
    fn level_scale() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0.0; 320]), 0.0);
        // Pleine échelle : au-delà de −10 dBFS.
        assert_eq!(level(&[1.0, -1.0, 1.0, -1.0]), 1.0);
        // −32,5 dBFS : à mi-hauteur.
        let a = 10f32.powf(-32.5 / 20.0);
        assert!((level(&[a, -a, a, -a]) - 0.5).abs() < 0.01);
    }

    /// Un mot ajouté sert dès la dictée suivante, sans recharger le moteur.
    #[test]
    fn a_new_word_does_not_reload_the_engine() {
        let mut cfg = AppConfig::default();
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
        let before = DictationSettings::new(&cfg, &chain);
        cfg.words.dictation = vec![Word {
            from: "Ibiki".into(),
            to: "Hibiki".into(),
        }];
        cfg.words.reading = vec![Word::default()];
        let after = DictationSettings::new(&cfg, &chain);
        assert_eq!(after.words, cfg.words.dictation);
        assert_ne!(before, after);
        assert!(!before.reloads(&after));
    }

    /// Les réglages suivent la chaîne de la dictée, pas le modèle de
    /// transcription de la configuration (celui des sous-titres).
    #[test]
    fn settings_follow_the_chain() {
        let mut cfg = AppConfig::default();
        cfg.gemini.transcribe_model = "gemini-b".into();
        cfg.dictation.correction_timeout_ms = 2_500;
        let mut chain = Chain::default();
        let listen = Pick::gemini(GeminiFamily::Transcribe, "gemini-a");
        let relay = Pick::engine(EngineId::Nemotron);
        let mut step = catalog::Step::new(Slot::Listen, listen.clone());
        step.backups = vec![relay.clone()];
        chain.steps.push(step);
        let fix = Pick::gemini(GeminiFamily::Text, "gemini-fix");
        let mut correct = catalog::Step::new(Slot::Correct, fix.clone());
        correct.on = false;
        chain.steps.push(correct);
        let s = DictationSettings::new(&cfg, &chain);
        assert_eq!(
            (&s.listen, &s.relays),
            (
                &Some(Listener::Gemini("gemini-a".into())),
                &vec![Listener::Local(voxbridge_core::config::LocalAsr::Nemotron)]
            )
        );
        assert_eq!((s.correction, s.translation), (None, None));
        let english = Pick::engine(EngineId::HyMt3);
        chain
            .steps
            .push(catalog::Step::new(Slot::Translate, english.clone()));
        assert_eq!(
            DictationSettings::new(&cfg, &chain).translation,
            Some(Translation {
                pick: english,
                target: Lang::new("en"),
            })
        );
        chain.steps.pop();
        chain.steps[1].on = true;
        let s = DictationSettings::new(&cfg, &chain);
        assert_eq!(
            s.correction,
            Some(Correction {
                pick: fix,
                timeout: Duration::from_millis(2_500),
            })
        );
        // Derrière un moteur de cet ordinateur, les relais dorment.
        chain.steps[0].pick = Pick::engine(EngineId::Cohere);
        let s = DictationSettings::new(&cfg, &chain);
        assert_eq!(
            (s.listen, s.relays),
            (
                Some(Listener::Local(voxbridge_core::config::LocalAsr::Cohere)),
                Vec::new()
            )
        );
    }
}
