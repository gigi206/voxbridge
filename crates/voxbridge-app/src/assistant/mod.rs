//! Assistant en direct (D5) : un fil lit la transcription des sous-titres
//! toutes les 100 ms, envoie les demandes (fiches du mode auto, réponse « à
//! dire » du mode sollicité, calculée d'avance) et publie des événements.
//! Chaque demande part dans son propre fil (jusqu'à 20 s d'attente). Le tri
//! du mode auto juge chaque réplique avant la demande de fiches ([`triage`]).
//! Logique : `voxbridge_core::assistant` ; client : `voxbridge_gemini::assist`.

pub mod cli;
pub mod runner;
pub mod screen;
pub mod triage;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use voxbridge_core::assistant::{
    ANTICIPATION_DELAY, Action, Anticipation, AskRequest, Auto, AutoStep, Card, CardsRequest,
    DailyCalls, EarlyPress, RawCard, Readiness, Reply, TriageItem, with_context,
};
use voxbridge_core::config::{AssistantConfig, TriageConfig};
use voxbridge_gemini::assist::Client;
use voxbridge_gemini::text::TextError;

use crate::overlay::SharedOverlay;
use crate::subtitles::{SharedTranscript, Subtitles, lock_transcript};
use triage::TriageClient;

/// Passage du fil de l'assistant.
const TICK: Duration = Duration::from_millis(100);

/// Tri : échecs de suite avant une pause, et sa durée ; pendant la pause,
/// toutes les répliques sont gardées (comme sans tri). Provisoire.
const TRIAGE_FAILURES: u32 = 3;
const TRIAGE_PAUSE: f64 = 60.0;

/// Réglages d'une session de l'assistant.
#[derive(Debug, Clone)]
pub struct AssistantSettings {
    pub auto: bool,
    /// Fiches du mode auto aussi à l'écran.
    pub cards_on_screen: bool,
    pub solicited: bool,
    pub model: String,
    pub backup: Option<String>,
    pub early: EarlyPress,
    pub context: String,
    /// Tri du mode auto, s'il est actif.
    pub triage: Option<TriageConfig>,
}

impl AssistantSettings {
    pub fn from_config(cfg: &AssistantConfig) -> Self {
        Self {
            auto: cfg.auto,
            cards_on_screen: cfg.auto && cfg.cards_on_screen,
            solicited: cfg.solicited,
            model: cfg.model.clone(),
            backup: cfg.backup_model.clone().filter(|m| *m != cfg.model),
            early: if cfg.immediate_press {
                EarlyPress::AskNow
            } else {
                EarlyPress::Wait
            },
            context: cfg.context.clone(),
            triage: (cfg.auto && cfg.triage.enabled && cfg.triage.is_complete())
                .then(|| cfg.triage.clone()),
        }
    }
}

/// Ce que publie l'assistant (horloge de la transcription, en secondes).
#[derive(Debug, Clone, PartialEq)]
pub enum AssistantEvent {
    /// Fiche du mode auto.
    Card { card: Card, at: f64 },
    /// Demande de fiches en échec (ses répliques seront redemandées).
    CardsFailed { message: String, at: f64 },
    /// Demande « à dire » envoyée ; `wanted` : à l'écran dès qu'elle arrive ;
    /// `update` : elle remplace la réponse à l'écran (même prise de parole,
    /// texte devenu définitif).
    Asked {
        id: u64,
        wanted: bool,
        update: bool,
        /// Réplique à laquelle elle répond.
        about: Option<Reply>,
        at: f64,
    },
    /// Morceau de la réponse `id`.
    Piece { id: u64, piece: String, at: f64 },
    /// Réponse `id` complète.
    Answered { id: u64, text: String, at: f64 },
    /// Réponse `id` en échec (jamais montrée par un appui).
    AnswerFailed { id: u64, message: String, at: f64 },
    /// Appui : mettre à l'écran la réponse `id` (reçue ou en cours).
    Show { id: u64, at: f64 },
    /// Appui : la réponse d'avance arrive.
    Waiting { at: f64 },
    /// Appui (ou fin d'attente) : la dernière réplique de l'interlocuteur
    /// n'est pas encore transcrite, rien de juste à montrer.
    NoText { at: f64 },
    /// Appui : toujours pas de texte au bout de 3 s (sous-titres traduits) ;
    /// message à l'écran, remplacé par la réponse dès qu'elle arrive.
    TextPending { at: f64 },
    /// Appels du jour au modèle principal (échecs compris).
    Calls { model: String, today: u32 },
    /// Verdict du tri sur une réplique.
    Triaged { keep: bool, p: f64, at: f64 },
    /// Tri en échec : la réplique est gardée ; `paused` : tri suspendu
    /// [`TRIAGE_PAUSE`] s après trop d'échecs de suite.
    TriageFailed {
        message: String,
        paused: bool,
        at: f64,
    },
}

enum Command {
    Press,
}

/// Fin d'une demande, rendue au fil de l'assistant.
enum Done {
    Cards {
        req: CardsRequest,
        result: Result<Vec<RawCard>, TextError>,
    },
    Ask {
        id: u64,
        result: Result<String, TextError>,
    },
    Triage {
        key: String,
        result: Result<f64, String>,
    },
}

/// Ce que l'assistant lit d'une session de sous-titres.
#[derive(Clone)]
pub struct Source {
    pub transcript: SharedTranscript,
    /// Origine de l'horloge de la transcription.
    pub t0: Instant,
    /// Voie Interlocuteur traduite.
    pub translated: bool,
    /// Superposition de la session (réponse à l'écran).
    pub overlay: SharedOverlay,
}

impl Source {
    pub fn of(session: &Subtitles) -> Self {
        Self {
            transcript: session.transcript(),
            t0: session.started(),
            translated: session.them_translated(),
            overlay: session.overlay_window(),
        }
    }
}

/// Assistant en cours : son fil.
pub struct Assistant {
    commands: mpsc::Sender<Command>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Assistant {
    /// Branche l'assistant sur la transcription de `source`.
    /// `triage_key` : clé de la passerelle du tri, s'il en faut une.
    pub fn start(
        source: &Source,
        settings: AssistantSettings,
        key: String,
        triage_key: Option<String>,
        events: mpsc::Sender<AssistantEvent>,
    ) -> Result<Self, String> {
        let readiness = if source.translated {
            Readiness::Settled
        } else {
            Readiness::AfterEnd {
                delay: ANTICIPATION_DELAY,
            }
        };
        let calls = Arc::new(Mutex::new(load_calls()));
        let client = Arc::new(Client::new(
            key,
            settings.model.clone(),
            settings.backup.clone(),
            calls.clone(),
        ));
        let triage = settings
            .triage
            .as_ref()
            .map(|cfg| Arc::new(TriageClient::new(cfg, triage_key)));
        let (commands, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            transcript: source.transcript.clone(),
            t0: source.t0,
            auto: settings.auto.then(|| {
                if triage.is_some() {
                    Auto::with_triage()
                } else {
                    Auto::new()
                }
            }),
            triage,
            triage_failures: 0,
            triage_paused_until: f64::NEG_INFINITY,
            anticipation: settings
                .solicited
                .then(|| Anticipation::new(readiness, settings.early)),
            settings,
            client,
            calls,
            events,
            in_flight: BTreeMap::new(),
        };
        let flag = stop.clone();
        let join = std::thread::Builder::new()
            .name("assistant".into())
            .spawn(move || worker.run(&rx, &flag))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            commands,
            stop,
            join: Some(join),
        })
    }

    /// Appui sur le raccourci (mode sollicité).
    pub fn press(&self) {
        let _ = self.commands.send(Command::Press);
    }
}

impl Drop for Assistant {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct Worker {
    transcript: SharedTranscript,
    t0: Instant,
    auto: Option<Auto>,
    triage: Option<Arc<TriageClient>>,
    triage_failures: u32,
    triage_paused_until: f64,
    anticipation: Option<Anticipation>,
    settings: AssistantSettings,
    client: Arc<Client>,
    calls: Arc<Mutex<DailyCalls>>,
    events: mpsc::Sender<AssistantEvent>,
    /// Réponses en cours : annulées quand une demande plus récente, non
    /// voulue, les rend inutiles.
    in_flight: BTreeMap<u64, (bool, Arc<AtomicBool>)>,
}

impl Worker {
    fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    fn emit(&self, event: AssistantEvent) {
        let _ = self.events.send(event);
    }

    fn run(mut self, commands: &mpsc::Receiver<Command>, stop: &AtomicBool) {
        let (done_tx, done_rx) = mpsc::channel();
        self.emit_calls();
        while !stop.load(Ordering::Relaxed) {
            match commands.recv_timeout(TICK) {
                Ok(Command::Press) => self.press(&done_tx),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            for done in done_rx.try_iter() {
                self.finish(done);
            }
            self.tick(&done_tx);
        }
        for (_, (_, cancel)) in std::mem::take(&mut self.in_flight) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    fn tick(&mut self, done: &mpsc::Sender<Done>) {
        let now = self.now();
        let (step, action) = {
            let t = lock_transcript(&self.transcript);
            let step = self.auto.as_mut().map(|a| a.step(&t, now));
            let action = self.anticipation.as_mut().and_then(|a| a.poll(&t, now));
            (step, action)
        };
        match step {
            Some(AutoStep::Send(req)) => self.send_cards(req, done),
            Some(AutoStep::Triage(items)) => self.judge(items, now, done),
            Some(AutoStep::Wait) | None => {}
        }
        if let Some(action) = action {
            self.act(action, done);
        }
    }

    /// Chaque réplique jugée dans son fil ; tri en pause : gardée tout de suite.
    fn judge(&mut self, items: Vec<TriageItem>, now: f64, done: &mpsc::Sender<Done>) {
        let client = self
            .triage
            .clone()
            .filter(|_| now >= self.triage_paused_until);
        for item in items {
            match &client {
                Some(client) => {
                    let (client, done) = (client.clone(), done.clone());
                    std::thread::spawn(move || {
                        let result = client.judge(&item.state);
                        let _ = done.send(Done::Triage {
                            key: item.key,
                            result,
                        });
                    });
                }
                None => {
                    if let Some(auto) = self.auto.as_mut() {
                        auto.verdict(&item.key, true);
                    }
                }
            }
        }
    }

    fn triaged(&mut self, key: &str, result: Result<f64, String>, at: f64) {
        let keep = match (result, &self.triage) {
            (Ok(p), Some(client)) => {
                self.triage_failures = 0;
                let keep = client.keeps(p);
                self.emit(AssistantEvent::Triaged { keep, p, at });
                keep
            }
            (Ok(_), None) => true,
            (Err(message), _) => {
                self.triage_failures += 1;
                let paused = self.triage_failures >= TRIAGE_FAILURES;
                if paused {
                    self.triage_failures = 0;
                    self.triage_paused_until = at + TRIAGE_PAUSE;
                }
                self.emit(AssistantEvent::TriageFailed {
                    message,
                    paused,
                    at,
                });
                true
            }
        };
        if let Some(auto) = self.auto.as_mut() {
            auto.verdict(key, keep);
        }
    }

    fn press(&mut self, done: &mpsc::Sender<Done>) {
        let now = self.now();
        let action = {
            let t = lock_transcript(&self.transcript);
            self.anticipation.as_mut().map(|a| a.press(&t, now))
        };
        if let Some(action) = action {
            self.act(action, done);
        }
    }

    fn act(&mut self, action: Action, done: &mpsc::Sender<Done>) {
        let at = self.now();
        match action {
            Action::Show(id) => self.emit(AssistantEvent::Show { id, at }),
            Action::Wait => self.emit(AssistantEvent::Waiting { at }),
            Action::NoText => self.emit(AssistantEvent::NoText { at }),
            Action::TextPending => self.emit(AssistantEvent::TextPending { at }),
            Action::Ask(req) => self.send_ask(req, done),
        }
    }

    fn send_cards(&self, req: CardsRequest, done: &mpsc::Sender<Done>) {
        let client = self.client.clone();
        let prompt = with_context(&self.settings.context, &req.prompt);
        let done = done.clone();
        std::thread::spawn(move || {
            let result = client.cards(&prompt);
            let _ = done.send(Done::Cards { req, result });
        });
    }

    fn send_ask(&mut self, req: AskRequest, done: &mpsc::Sender<Done>) {
        // Une demande d'avance plus récente rend inutiles les précédentes que
        // personne n'attend.
        for (wanted, cancel) in self.in_flight.values() {
            if !wanted {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.in_flight.insert(req.id, (req.wanted, cancel.clone()));
        self.emit(AssistantEvent::Asked {
            id: req.id,
            wanted: req.wanted,
            update: req.update,
            about: req.about.clone(),
            at: self.now(),
        });
        let client = self.client.clone();
        let prompt = with_context(&self.settings.context, &req.prompt);
        let (events, done, t0, id) = (self.events.clone(), done.clone(), self.t0, req.id);
        std::thread::spawn(move || {
            let result = client.ask(&prompt, &cancel, &mut |piece| {
                let _ = events.send(AssistantEvent::Piece {
                    id,
                    piece: piece.to_owned(),
                    at: t0.elapsed().as_secs_f64(),
                });
            });
            let _ = done.send(Done::Ask { id, result });
        });
    }

    fn finish(&mut self, done: Done) {
        let at = self.now();
        match done {
            Done::Triage { key, result } => {
                self.triaged(&key, result, at);
                return;
            }
            Done::Cards { req, result } => {
                if let Some(auto) = self.auto.as_mut() {
                    match result {
                        Ok(raw) => {
                            for card in auto.succeeded(&req, raw) {
                                let _ = self.events.send(AssistantEvent::Card { card, at });
                            }
                        }
                        Err(e) => {
                            auto.failed(at);
                            let message = e.to_string();
                            let _ = self
                                .events
                                .send(AssistantEvent::CardsFailed { message, at });
                        }
                    }
                }
            }
            Done::Ask { id, result } => {
                self.in_flight.remove(&id);
                if let Some(a) = self.anticipation.as_mut() {
                    match result {
                        Ok(text) => {
                            a.answered(id);
                            let _ = self.events.send(AssistantEvent::Answered { id, text, at });
                        }
                        // Annulée parce que dépassée : rien à signaler.
                        Err(TextError::Cancelled) => {}
                        Err(e) => {
                            a.failed(id, at);
                            let message = e.to_string();
                            let _ =
                                self.events
                                    .send(AssistantEvent::AnswerFailed { id, message, at });
                        }
                    }
                }
            }
        }
        save_calls(&self.calls.lock().expect("appels du jour"));
        self.emit_calls();
    }

    fn emit_calls(&self) {
        let today = self
            .calls
            .lock()
            .expect("appels du jour")
            .count(&self.settings.model, unix_now());
        self.emit(AssistantEvent::Calls {
            model: self.settings.model.clone(),
            today,
        });
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Appels du jour, gardés dans `~/.local/state/voxbridge/assistant-calls.json`.
fn calls_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("voxbridge/assistant-calls.json"))
}

fn load_calls() -> DailyCalls {
    calls_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_calls(calls: &DailyCalls) {
    let (Some(path), Ok(text)) = (calls_path(), serde_json::to_string(calls)) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_follow_the_configuration() {
        let mut cfg = AssistantConfig::default();
        let s = AssistantSettings::from_config(&cfg);
        assert!(s.solicited && !s.auto);
        // Sans mode auto, pas de fiche à montrer.
        assert!(!s.cards_on_screen);
        assert_eq!(s.early, EarlyPress::Wait);
        assert_eq!(s.backup, None);
        cfg.immediate_press = true;
        cfg.backup_model = Some(cfg.model.clone());
        cfg.auto = true;
        let s = AssistantSettings::from_config(&cfg);
        assert!(s.cards_on_screen);
        assert_eq!(s.early, EarlyPress::AskNow);
        // Un secours identique au modèle choisi n'en est pas un.
        assert_eq!(s.backup, None);
    }
}
