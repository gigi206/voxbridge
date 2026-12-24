//! Dictée : maintenir le raccourci, parler, relâcher. Le micro n'est ouvert
//! que pendant l'appui ; le texte vient du moteur d'écoute de la chaîne de la
//! dictée ([`listeners`] : Gemini en direct, un moteur local, ou un service
//! qui transcrit l'énoncé entier ; ses relais dans l'ordre s'il échoue),
//! puis d'une correction facultative par un modèle texte, puis d'une
//! traduction facultative sur cet ordinateur.

pub(crate) mod focus;
mod gnome_keyboard;
mod hands_free;
pub mod keymap;
pub mod launcher;
pub mod listeners;
pub(crate) mod local;
pub mod portal;
pub mod service;

use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxbridge_core::catalog::{self, Activity, Chain, EngineId, GeminiFamily, Pick, Slot};
use voxbridge_core::config::{AppConfig, DictationOutput, DictationTrigger, Lang};
use voxbridge_core::local_translation::pieces;
use voxbridge_core::stt::{STT_RATE, SttEvent, dictation_text};
use voxbridge_core::words::{self, Word};
use voxbridge_gemini::stt::{GeminiStt, Mode, TranscribeConfig};
use voxbridge_gemini::text::{self, TextError};

use crate::flows::{SharedPw, lock};
use crate::i18n::{self, tr};
use crate::listen_setup::gemini_languages;
use crate::subtitles::local_translation::LocalTranslator;
use hands_free::HandsFree;
pub(crate) use hands_free::{longest_minutes, silence_seconds};
pub use listeners::Listener;
use listeners::{Hosted, Relays};
use local::{LocalEngine, LocalUtterance};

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
/// Attente maximale du texte de Gemini après le relâchement (le moteur
/// abandonne de lui-même avant : 3 s, plus l'ouverture de la session).
const GEMINI_WAIT: Duration = Duration::from_secs(15);
/// Attente maximale de l'arrêt du thread de dictée.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// Correction suspendue après un refus pour quota sans délai annoncé.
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

    /// Le profil de l'application `app`, s'il y en a un.
    pub fn profile_for(&self, app: &str) -> Option<AppProfile> {
        let takes = |p: &&AppProfile| p.apps.iter().any(|a| a == app);
        self.per_app.iter().find(takes).cloned()
    }

    /// Un moteur demande la clé Gemini : l'écoute, un relais ou la correction.
    pub fn uses_gemini(&self) -> bool {
        let listens = |l: &Listener| matches!(l, Listener::Gemini(_));
        self.listen.iter().chain(&self.relays).any(listens)
            || self
                .correction
                .as_ref()
                .is_some_and(|c| matches!(c.pick.engine, EngineId::Gemini(_)))
            || self.per_app.iter().any(|p| p.settings.uses_gemini())
    }

    /// Passer à `next` lève la pause d'un quota de correction : le quota est
    /// celui d'une clé et d'un modèle.
    fn lifts_quota_pause(&self, next: &Self, key_changed: bool) -> bool {
        key_changed || self.correction != next.correction
    }

    /// Passer à `next` recharge le moteur d'écoute (le relais qui le
    /// remplace sans clé compris).
    pub fn reloads(&self, next: &Self) -> bool {
        self.listen != next.listen
            || self.relays != next.relays
            || self.language != next.language
            || self.smart != next.smart
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DictationEvent {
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
    Notice(String),
    /// Échec d'un appui (le suivant peut réussir), ou moteur indisponible.
    Failed(String),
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
    /// De l'ouverture du micro au premier son reçu.
    pub mic_delay: Option<Duration>,
    /// Ce qu'il faut en faire : rien pour un essai, sinon le réglage de
    /// sortie, l'appui venant du raccourci ([`Dictation::press_to_deliver`]).
    pub deliver: Option<DictationOutput>,
    /// Profil pris pour l'application active, s'il a remplacé les réglages.
    pub profile: Option<String>,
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
    /// Quota du jour atteint : plus de correction jusqu'à demain.
    Quota,
    /// Réponse écartée : ce n'était pas une correction du texte.
    NotACorrection,
    /// Refus ou absence de réponse ; le message du service.
    Failed(String),
}

impl Skip {
    /// En français, pour la ligne de commande.
    pub fn text(&self) -> String {
        match self {
            Skip::Quota => tr!("dictation.daily_quota_for_correction_reached").into(),
            Skip::NotACorrection => tr!("dictation.model_answer_discarded_not_a_correction").into(),
            Skip::Failed(e) => e.clone(),
        }
    }
}

enum Cmd {
    Press(Press),
    Release,
    /// Le raccourci de nouveau enfoncé, son relâchement perdu (répétition des
    /// touches coupée).
    PressAgain(Option<Box<AppProfile>>),
    Update(Box<DictationSettings>, Option<String>),
    /// Un modèle a été téléchargé ou supprimé.
    ModelsChanged,
    Quit,
}

/// Un appui.
#[derive(Debug, Clone, PartialEq)]
struct Press {
    /// Son texte sera à taper.
    to_deliver: bool,
    /// Profil de l'application active, à la place des réglages en cours.
    profile: Option<Box<AppProfile>>,
}

impl Press {
    /// Mains libres : son profil le dit, sinon les réglages (`base`).
    fn hands_free(&self, base: DictationTrigger) -> bool {
        let trigger = self.profile.as_ref().map_or(base, |p| p.settings.trigger);
        trigger == DictationTrigger::HandsFree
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
    /// clé Gemini (sans clé, le moteur local de relais sert de moteur).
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
                let mut worker = Worker {
                    pw,
                    settings,
                    key,
                    events,
                    notify,
                    primary: Primary::None(String::new()),
                    relays: Relays::new(Vec::new()),
                    correction_paused: None,
                };
                worker.load();
                worker.run(&rx);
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
        let profile = profile.map(Box::new);
        let _ = self.tx.send(Cmd::Press(Press {
            to_deliver,
            profile,
        }));
    }

    pub fn release(&self) {
        let _ = self.tx.send(Cmd::Release);
    }

    /// Le raccourci de nouveau enfoncé sans relâchement vu : il arrête
    /// l'écoute, ou en ouvre une en mains libres.
    pub fn press_again(&self, profile: Option<AppProfile>) {
        let _ = self.tx.send(Cmd::PressAgain(profile.map(Box::new)));
    }

    /// Nouveaux réglages ou nouvelle clé (appliqués après l'appui en cours) ;
    /// le moteur n'est rechargé que si l'écoute, ses relais, la langue, le
    /// mode ou la clé changent ([`DictationSettings::reloads`]).
    pub fn update(&self, settings: DictationSettings, key: Option<String>) {
        let _ = self.tx.send(Cmd::Update(Box::new(settings), key));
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

/// Appui en cours.
struct Listening {
    consumer: rtrb::Consumer<f32>,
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

/// Appuis reçus pendant qu'un autre s'achève.
#[derive(Default)]
struct Waiting {
    /// Celui qui est encore tenu.
    held: Option<Press>,
    /// Un appui complet est passé sans être écouté.
    lost: bool,
}

impl Waiting {
    fn press(&mut self, press: Press, base: DictationTrigger) {
        // Mains libres : un second appui annule celui qui attendait.
        if self.held.take_if(|held| held.hands_free(base)).is_some() {
            self.lost = true;
        } else {
            self.held = Some(press);
        }
    }

    /// Relâchement ; vrai s'il est celui d'un appui en attente.
    fn release(&mut self) -> bool {
        let was = self.held.take().is_some();
        self.lost |= was;
        was
    }

    /// Ce qu'une commande du raccourci ou du bouton veut dire. Elle concerne
    /// l'appui qui attend, sinon celui qu'on écoute (`listening` : en mains
    /// libres ?), sinon celui qu'elle porte : chacun a sa façon de dicter. En
    /// mains libres, seuls les appuis comptent.
    fn hear(&self, cmd: Cmd, listening: Option<bool>, base: DictationTrigger) -> Option<Cmd> {
        let current = self.held.as_ref().map(|p| p.hands_free(base)).or(listening);
        match cmd {
            Cmd::Release if current == Some(true) => None,
            Cmd::PressAgain(profile) => {
                let press = Press {
                    to_deliver: true,
                    profile,
                };
                Some(if current.unwrap_or_else(|| press.hands_free(base)) {
                    Cmd::Press(press)
                } else {
                    Cmd::Release
                })
            }
            cmd => Some(cmd),
        }
    }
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
    /// Correction suspendue jusqu'à cet instant (quota du jour).
    correction_paused: Option<Instant>,
}

impl Worker {
    fn send(&self, event: DictationEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }

    fn load(&mut self) {
        self.relays = Relays::new(self.settings.relays.clone());
        let Some(listen) = self.settings.listen.clone() else {
            return self.unavailable(tr!("dictation.no_listening_engine_chosen").into());
        };
        // Sans clé, le premier relais qui transcrit un énoncé entier écoute
        // à la place de Gemini ; les suivants restent ses relais.
        let listen = match (listen, &self.key) {
            (Listener::Gemini(_), None) => {
                let stand_in = self.settings.relays.iter().find(|r| r.takes_whole());
                let Some(stand_in) = stand_in.cloned() else {
                    return self.unavailable(i18n::no_gemini_key().into());
                };
                let name = stand_in.name();
                let others = self.settings.relays.iter().filter(|r| **r != stand_in);
                self.relays = Relays::new(others.cloned().collect());
                self.send(DictationEvent::Notice(tr!(
                    "dictation.no_gemini_key_dictating_with"
                )));
                stand_in
            }
            (listen, _) => listen,
        };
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

    fn apply_update(&mut self, settings: DictationSettings, key: Option<String>) {
        let reload = self.settings.reloads(&settings) || key != self.key;
        if self.settings.lifts_quota_pause(&settings, key != self.key) {
            self.correction_paused = None;
        }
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
        } else {
            // La clé d'un service a pu changer (l'interface envoie alors
            // les mêmes réglages) : relue, sans recharger un moteur local.
            if let Primary::Service(hosted) = &mut self.primary {
                hosted.reread_key();
            }
            self.relays.reread_keys();
        }
    }

    fn retry_loading(&mut self) {
        if matches!(self.primary, Primary::None(_)) {
            self.load();
        } else {
            self.relays.forget_failures();
        }
    }

    fn unavailable(&mut self, reason: String) {
        self.send(DictationEvent::Failed(reason.clone()));
        self.primary = Primary::None(reason);
    }

    fn run(&mut self, rx: &mpsc::Receiver<Cmd>) {
        let mut listening: Option<Listening> = None;
        let mut waiting = Waiting::default();
        let mut pending: Option<(DictationSettings, Option<String>)> = None;
        let mut models_changed = false;
        loop {
            if listening.is_none() {
                if let Some((settings, key)) = pending.take() {
                    self.apply_update(settings, key);
                }
                if std::mem::take(&mut models_changed) {
                    self.retry_loading();
                }
            }
            let wait = if listening.is_some() { TICK } else { IDLE_TICK };
            // Façon de dicter d'un appui sans profil, hors de celle que porte
            // l'écoute en cours.
            let base = match (&pending, listening.as_ref().and_then(|l| l.base.as_deref())) {
                (Some((next, _)), _) => next.trigger,
                (None, Some(set_aside)) => set_aside.trigger,
                (None, None) => self.settings.trigger,
            };
            let hands_free = listening.as_ref().map(|l| l.hands_free.is_some());
            let received = match rx.recv_timeout(wait) {
                Ok(cmd) => waiting
                    .hear(cmd, hands_free, base)
                    .ok_or(mpsc::RecvTimeoutError::Timeout),
                Err(e) => Err(e),
            };
            match received {
                Ok(Cmd::Update(settings, key)) => pending = Some((*settings, key)),
                Ok(Cmd::ModelsChanged) => models_changed = true,
                Ok(Cmd::Press(press)) => match &mut listening {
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
                Ok(Cmd::Release) => {
                    if !waiting.release()
                        && let Some(l) = &mut listening
                    {
                        l.released_at.get_or_insert_with(Instant::now);
                    }
                }
                Ok(Cmd::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // Déjà relâché : le texte de cet appui est encore rendu.
                    if let Some(l) = listening.take_if(|l| l.released_at.is_some()) {
                        self.finish(l);
                    }
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                // Déjà traduit par `Waiting::hear`.
                Ok(Cmd::PressAgain(_)) => {}
            }
            if let Some(l) = &mut listening {
                self.pump(l);
                // Mains libres : silence ou durée maximale.
                let now = Instant::now();
                if l.released_at.is_none()
                    && l.hands_free.as_ref().is_some_and(|h| h.over(l.opened, now))
                {
                    l.released_at = Some(now);
                }
                if l.released_at.is_some_and(|t| t.elapsed() >= RELEASE_TAIL) {
                    let l = listening.take().expect("appui en cours");
                    self.finish(l);
                    // Appuis arrivés pendant la reconnaissance.
                    for cmd in rx.try_iter() {
                        let base = pending
                            .as_ref()
                            .map_or(self.settings.trigger, |(next, _)| next.trigger);
                        let Some(cmd) = waiting.hear(cmd, None, base) else {
                            continue;
                        };
                        match cmd {
                            Cmd::Press(press) => waiting.press(press, base),
                            Cmd::Release => {
                                waiting.release();
                            }
                            Cmd::PressAgain(_) => {}
                            Cmd::Update(settings, key) => pending = Some((*settings, key)),
                            Cmd::ModelsChanged => models_changed = true,
                            Cmd::Quit => return,
                        }
                    }
                    if let Some((settings, key)) = pending.take() {
                        self.apply_update(settings, key);
                    }
                    let Waiting { held, lost } = std::mem::take(&mut waiting);
                    if lost {
                        self.send(DictationEvent::Notice(
                            tr!("dictation.press_ignored").into(),
                        ));
                    }
                    if let Some(press) = held {
                        self.send(DictationEvent::Notice(
                            tr!("dictation.start_of_the_press_lost_the").into(),
                        ));
                        listening = self.press(press);
                    }
                }
            } else {
                self.idle_events();
            }
        }
        if listening.is_some() {
            let _ = lock(&self.pw).stop_dictation_mic();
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
        let listening = self.listen_for(press.to_deliver);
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

    fn listen_for(&mut self, to_deliver: bool) -> Option<Listening> {
        if let Primary::None(reason) = &self.primary {
            self.send(DictationEvent::Failed(reason.clone()));
            return None;
        }
        let target = match &self.settings.mic {
            Some(mic) => Ok(mic.clone()),
            None => match lock(&self.pw).default_source() {
                Ok(Some(source)) => Ok(source),
                Ok(None) => Err(i18n::no_mic().to_owned()),
                Err(e) => Err(e.to_string()),
            },
        };
        let target = match target {
            Ok(target) => target,
            Err(e) => {
                self.send(DictationEvent::Failed(e));
                return None;
            }
        };
        let lang = self.settings.language.clone();
        let mut local = None;
        match &self.primary {
            // La connexion s'ouvre pendant que le micro démarre.
            Primary::Gemini(stt, rx) => {
                rx.try_iter().for_each(drop);
                stt.set_session(gemini_languages(&lang), self.settings.smart);
                stt.begin();
            }
            Primary::Local(engine) => match engine.start(&lang) {
                Ok(utterance) => local = Some(utterance),
                Err(e) => {
                    self.send(DictationEvent::Failed(e));
                    return None;
                }
            },
            // L'énoncé est gardé, puis envoyé entier au relâchement.
            Primary::Service(..) => {}
            Primary::None(_) => unreachable!("vérifié plus haut"),
        }
        let (producer, consumer) = rtrb::RingBuffer::new(RING);
        let opened = Instant::now();
        if let Err(e) = lock(&self.pw).start_dictation_mic(&target, STT_RATE, producer) {
            if let Primary::Gemini(stt, _) = &self.primary {
                stt.end();
            }
            self.send(DictationEvent::Failed(tr!("dictation.microphone")));
            return None;
        }
        self.send(DictationEvent::Listening);
        // Chargé après l'ouverture du micro : le son du début est gardé.
        let hands_free = (self.settings.trigger == DictationTrigger::HandsFree).then(|| {
            let (hands_free, error) = HandsFree::new();
            if let Some(e) = error {
                self.send(DictationEvent::Notice(e));
            }
            hands_free
        });
        Some(Listening {
            consumer,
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
        if self.settings.language.primary() == translation.target.primary() {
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
        let _ = lock(&self.pw).stop_dictation_mic();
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
                    None => wait_gemini(rx),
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
        self.send(DictationEvent::Done(Outcome {
            text,
            engine,
            speech: Duration::from_secs_f64(l.total as f64 / f64::from(STT_RATE)),
            after_release: released.elapsed(),
            correction,
            translation,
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
        if let Some(until) = self.correction_paused {
            if Instant::now() < until {
                return CorrectionResult::Skipped(Skip::Quota);
            }
            self.correction_paused = None;
        }
        let model = match (&correction.pick.engine, &correction.pick.model) {
            (EngineId::Gemini(GeminiFamily::Text), Some(model)) => model.clone(),
            _ => {
                return CorrectionResult::Skipped(Skip::Failed(
                    tr!("dictation.this_model_cant_correct_dictation_yet").into(),
                ));
            }
        };
        let (timeout, key) = (correction.timeout, key.clone());
        self.send(DictationEvent::Correcting);
        let t = Instant::now();
        let vocabulary = words::vocabulary(&self.settings.words);
        match text::correct(
            &key,
            &model,
            text,
            self.settings.language.as_str(),
            timeout,
            &vocabulary,
        ) {
            Ok(fixed) if text::plausible(text, &fixed) => {
                let raw = std::mem::replace(text, dictation_text(&fixed));
                CorrectionResult::Applied {
                    took: t.elapsed(),
                    raw,
                }
            }
            Ok(_) => CorrectionResult::Skipped(Skip::NotACorrection),
            Err(TextError::RateLimited {
                retry_after,
                daily: true,
                ..
            }) => {
                self.correction_paused = Some(Instant::now() + retry_after.unwrap_or(QUOTA_PAUSE));
                CorrectionResult::Skipped(Skip::Quota)
            }
            Err(e) => CorrectionResult::Skipped(Skip::Failed(e.to_string())),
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
                .translate_all(pieces, wait, || false)
                .whole(&target)
        });
        translated(text, result, t.elapsed())
    }
}

/// Texte (ou échec) de l'énoncé que Gemini termine.
fn wait_gemini(rx: &mpsc::Receiver<SttEvent>) -> Result<String, String> {
    let deadline = Instant::now() + GEMINI_WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(SttEvent::Final { text, .. }) => return Ok(text),
            Ok(SttEvent::Failed(e)) => return Err(e),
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
    use super::*;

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

    const HOLD: DictationTrigger = DictationTrigger::Hold;
    const FREE: DictationTrigger = DictationTrigger::HandsFree;

    fn press(to_deliver: bool) -> Press {
        Press {
            to_deliver,
            profile: None,
        }
    }

    /// Profil d'application qui dicte de cette façon.
    fn profile_with(trigger: DictationTrigger) -> Option<Box<AppProfile>> {
        let cfg = AppConfig::default();
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
        let mut settings = DictationSettings::new(&cfg, &chain);
        settings.trigger = trigger;
        Some(Box::new(AppProfile {
            name: "Mail".into(),
            apps: Vec::new(),
            settings,
        }))
    }

    /// Un appui complet reçu pendant la reconnaissance est dit perdu ; un
    /// appui encore tenu attend.
    #[test]
    fn a_press_made_while_recognizing_is_not_lost_in_silence() {
        let mut waiting = Waiting::default();
        assert!(!waiting.release());
        waiting.press(press(true), HOLD);
        assert!(waiting.release() && waiting.lost);
        waiting.press(press(false), HOLD);
        assert_eq!(waiting.held, Some(press(false)));
        // Mains libres : un second appui annule celui qui attendait.
        let mut waiting = Waiting::default();
        waiting.press(press(true), FREE);
        waiting.press(press(true), FREE);
        assert!(waiting.held.is_none() && waiting.lost);
    }

    /// Un relâchement concerne l'appui qui attend : sa façon de dicter compte,
    /// pas celle de la dictée qui s'achève.
    #[test]
    fn a_waiting_press_is_read_with_its_own_trigger() {
        // La dictée qui finit est en mains libres, l'appui en attente non :
        // son relâchement l'enlève, sinon le micro resterait ouvert.
        let mut waiting = Waiting::default();
        waiting.press(press(true), HOLD);
        assert!(matches!(
            waiting.hear(Cmd::Release, Some(true), HOLD),
            Some(Cmd::Release)
        ));
        // Et l'inverse : le relâchement d'un appui mains libres ne l'enlève pas.
        let mut waiting = Waiting::default();
        let free = Press {
            to_deliver: true,
            profile: profile_with(FREE),
        };
        waiting.press(free, HOLD);
        assert!(waiting.hear(Cmd::Release, Some(false), HOLD).is_none());
        // Son second appui l'annule, même sans profil.
        waiting.press(press(true), HOLD);
        assert!(waiting.held.is_none() && waiting.lost);
    }

    #[test]
    fn hands_free_only_counts_presses() {
        let idle = Waiting::default();
        assert!(idle.hear(Cmd::Release, Some(true), HOLD).is_none());
        assert!(matches!(
            idle.hear(Cmd::Release, Some(false), FREE),
            Some(Cmd::Release)
        ));
        let again = || Cmd::PressAgain(None);
        assert!(matches!(
            idle.hear(again(), Some(true), HOLD),
            Some(Cmd::Press(Press {
                to_deliver: true,
                ..
            }))
        ));
        assert!(matches!(
            idle.hear(again(), Some(false), FREE),
            Some(Cmd::Release)
        ));
        assert!(matches!(
            idle.hear(Cmd::Press(press(false)), None, FREE),
            Some(Cmd::Press(Press {
                to_deliver: false,
                ..
            }))
        ));
        // Au repos, le profil de l'appui dit sa façon de dicter ; pendant une
        // écoute, c'est celle qui a commencé.
        let again = || Cmd::PressAgain(profile_with(FREE));
        assert!(matches!(
            idle.hear(again(), None, HOLD),
            Some(Cmd::Press(_))
        ));
        assert!(matches!(
            idle.hear(again(), Some(false), HOLD),
            Some(Cmd::Release)
        ));
        let again = || Cmd::PressAgain(profile_with(HOLD));
        assert!(matches!(idle.hear(again(), None, FREE), Some(Cmd::Release)));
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
        mail.listen = Some(Listener::Gemini("m".into()));
        settings.per_app = vec![AppProfile {
            name: "Mail".into(),
            apps: vec!["thunderbird".into()],
            settings: mail,
        }];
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

    #[test]
    fn a_new_key_or_correction_model_lifts_the_quota_pause() {
        let cfg = AppConfig::default();
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
        let before = DictationSettings::new(&cfg, &chain);
        let mut after = before.clone();
        assert!(!before.lifts_quota_pause(&after, false));
        assert!(before.lifts_quota_pause(&after, true));
        after.smart = !after.smart;
        assert!(!before.lifts_quota_pause(&after, false));
        after.correction = Some(Correction {
            pick: Pick::new(EngineId::Gemini(GeminiFamily::Text), Some("autre".into())),
            timeout: Duration::from_secs(3),
        });
        assert!(before.lifts_quota_pause(&after, false));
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
