//! Assistant en direct (D5) : un fil lit la transcription des sous-titres
//! toutes les 100 ms, envoie les demandes (fiches du mode auto, réponse « à
//! dire » du mode sollicité, calculée d'avance) et publie des événements.
//! Chaque demande part dans son propre fil (jusqu'à 20 s d'attente). Le tri
//! du mode auto juge chaque réplique avant la demande de fiches ([`triage`]).
//! Logique : `voxbridge_core::assistant` ; client : `voxbridge_gemini::assist`.

pub mod cli;
pub mod local_server;
pub mod runner;
pub mod screen;
pub mod triage;
pub mod trial;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use voxbridge_core::assistant::{
    ANTICIPATION_DELAY, Action, Anticipation, AskRequest, Auto, AutoStep, Card, CardsRequest,
    DailyCalls, EarlyPress, RawCard, Readiness, Reply, TriageItem, with_context,
};
use voxbridge_core::config::{
    AssistantConfig, DecisionEndpoint, EndpointError, ServiceConfig, TextEndpoint, TriageProtocol,
};
use voxbridge_gemini::assist::{Backend, Client, Target};
use voxbridge_gemini::text::TextError;

use crate::i18n::tr;
use crate::overlay::SharedOverlay;
use crate::seance::{SharedTranscript, lock_transcript};
use crate::subtitles::Subtitles;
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
    /// Modèles de texte des fiches et de « à dire » : choix, puis secours
    /// (un modèle qui ne peut pas servir y est gardé avec sa raison).
    pub cards: Vec<Result<TextEndpoint, EndpointError>>,
    pub ask: Vec<Result<TextEndpoint, EndpointError>>,
    pub early: EarlyPress,
    pub context: String,
    /// Serveurs du tri du mode auto, dans l'ordre (choix, secours) ; aucun :
    /// pas de tri.
    pub triage: Vec<DecisionEndpoint>,
}

impl AssistantSettings {
    /// `services` : ceux des Options (serveur du tri).
    pub fn from_config(cfg: &AssistantConfig, services: &[ServiceConfig]) -> Self {
        Self {
            auto: cfg.auto,
            cards_on_screen: cfg.auto && cfg.cards_on_screen,
            solicited: cfg.solicited,
            cards: cfg.cards_chain(services),
            ask: cfg.ask_chain(services),
            early: if cfg.immediate_press {
                EarlyPress::AskNow
            } else {
                EarlyPress::Wait
            },
            context: cfg.context.clone(),
            triage: if cfg.auto && cfg.triage.enabled {
                cfg.triage.chain(services)
            } else {
                Vec::new()
            },
        }
    }
}

impl AssistantSettings {
    /// Modèle dont on compte les appels du jour : celui de « à dire » en
    /// mode sollicité, sinon celui des fiches.
    pub fn main_model(&self) -> Option<&TextEndpoint> {
        let chain = if self.solicited {
            &self.ask
        } else {
            &self.cards
        };
        chain.first().and_then(|r| r.as_ref().ok())
    }
}

/// Modèles de texte d'une session, clés comprises (choix puis secours).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextAccess {
    pub cards: Vec<Target>,
    pub ask: Vec<Target>,
}

impl TextAccess {
    /// Clé de chaque modèle : celle de Gemini, ou celle de son service. Un
    /// modèle sans clé ou qui ne peut pas servir est écarté (remarques en
    /// second) ; `Err` quand un mode actif n'a plus aucun modèle.
    pub fn resolve(
        settings: &AssistantSettings,
        gemini_key: Option<&str>,
        service_key: impl Fn(&str) -> Option<String>,
    ) -> Result<(Self, Vec<String>), String> {
        let mut notes: Vec<String> = Vec::new();
        let mut target = |r: &Result<TextEndpoint, EndpointError>| {
            let why = match r {
                Err(e) => tr(
                    format!("modèle de texte écarté : {e}"),
                    format!("text model set aside: {e}"),
                    format!("已排除文本模型：{e}"),
                ),
                Ok(ep) => match Self::target(ep, gemini_key, &service_key) {
                    Ok(t) => return Some(t),
                    Err(why) => why,
                },
            };
            if !notes.contains(&why) {
                notes.push(why);
            }
            None
        };
        let cards: Vec<Target> = settings.cards.iter().filter_map(&mut target).collect();
        let ask: Vec<Target> = settings.ask.iter().filter_map(&mut target).collect();
        let empty = |mode: &str| {
            let why = if notes.is_empty() {
                tr("aucun choisi", "none chosen", "未选择").to_owned()
            } else {
                notes.join(tr(" ; ", "; ", "；"))
            };
            tr(
                format!("aucun modèle de texte pour {mode} ({why})"),
                format!("no text model for {mode} ({why})"),
                format!("{mode}没有文本模型（{why}）"),
            )
        };
        if settings.auto && cards.is_empty() {
            return Err(empty(tr("les fiches", "cards", "卡片")));
        }
        if settings.solicited && ask.is_empty() {
            return Err(empty(tr("« à dire »", "“what to say”", "“回答建议”")));
        }
        Ok((Self { cards, ask }, notes))
    }

    /// `ep` avec sa clé (celle de Gemini, ou celle de son service), ou
    /// pourquoi il est écarté.
    pub fn target(
        ep: &TextEndpoint,
        gemini_key: Option<&str>,
        service_key: &impl Fn(&str) -> Option<String>,
    ) -> Result<Target, String> {
        match &ep.service {
            None => match gemini_key {
                Some(key) => Ok(Target::gemini(&ep.model, key)),
                None => {
                    let model = &ep.model;
                    Err(tr(
                        format!("{model} écarté : clé Gemini absente"),
                        format!("{model} set aside: Gemini key missing"),
                        format!("已排除 {model}：缺少 Gemini 密钥"),
                    ))
                }
            },
            Some(s) => {
                match voxbridge_core::config::service_credential(&s.id, s.keyless, service_key) {
                    Some(key) => Ok(Target {
                        model: ep.model.clone(),
                        backend: if s.protocol == TriageProtocol::Anthropic {
                            Backend::Anthropic {
                                base_url: s.base_url.clone(),
                                key,
                            }
                        } else {
                            Backend::OpenAi {
                                base_url: s.base_url.clone(),
                                key,
                            }
                        },
                    }),
                    None => {
                        let (model, name) = (&ep.model, &s.name);
                        Err(tr(
                            format!("{model} écarté : aucune clé pour {name}"),
                            format!("{model} set aside: no key for {name}"),
                            format!("已排除 {model}：{name} 没有密钥"),
                        ))
                    }
                }
            }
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
    /// Appels du jour au modèle principal (échecs compris) ; `model` : son
    /// nom affiché, avec son service s'il n'est pas Gemini.
    Calls { model: String, today: u32 },
    /// Verdict du tri sur une réplique ; `relayed` : donné par le secours.
    Triaged {
        keep: bool,
        p: f64,
        relayed: bool,
        at: f64,
    },
    /// Aucun serveur du tri n'a répondu : la réplique est gardée.
    TriageFailed { message: String, at: f64 },
    /// Un serveur du tri est sauté [`TRIAGE_PAUSE`] s après
    /// [`TRIAGE_FAILURES`] échecs de suite.
    TriagePaused { model: String, at: f64 },
    /// d3-mini sur cette machine : lancé, prêt, arrêté, ou impossible à
    /// lancer (`local_server`, émis par le fil de l'assistant de la session).
    TriageServer { message: String, at: f64 },
    /// Au démarrage : modèle de texte écarté (clé absente, service retiré),
    /// un autre de la chaîne sert.
    Notice { message: String, at: f64 },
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
        outcome: ChainOutcome,
    },
}

/// Accès à un serveur du tri : sa clé, et ce qui dit qu'il est prêt
/// (d3-mini lancé par voxbridge : sauté tant qu'il charge).
#[derive(Debug, Clone, Default)]
pub struct TriageAccess {
    pub key: Option<String>,
    pub ready: Option<Arc<AtomicBool>>,
}

/// Serveur de décision et sa pause : après [`TRIAGE_FAILURES`] échecs de
/// suite, il est sauté [`TRIAGE_PAUSE`] s (le suivant de la chaîne répond).
struct Judge {
    client: Arc<TriageClient>,
    model: String,
    failures: u32,
    paused_until: f64,
    /// `None` : prêt d'office.
    ready: Option<Arc<AtomicBool>>,
}

impl Judge {
    fn open(&self, now: f64) -> bool {
        now >= self.paused_until
            && self
                .ready
                .as_ref()
                .is_none_or(|r| r.load(Ordering::Relaxed))
    }

    /// Échec à `now` : vrai s'il passe en pause.
    fn failed(&mut self, now: f64) -> bool {
        self.failures += 1;
        if self.failures < TRIAGE_FAILURES {
            return false;
        }
        self.failures = 0;
        self.paused_until = now + TRIAGE_PAUSE;
        true
    }
}

/// Une réplique jugée par la chaîne : le serveur qui a répondu (indice,
/// probabilité) et ceux qui ont échoué avant lui.
#[derive(Debug, Clone, PartialEq)]
struct ChainOutcome {
    answered: Option<(usize, f64)>,
    failures: Vec<(usize, String)>,
}

/// Essaie les serveurs `order` dans l'ordre, jusqu'au premier qui répond.
fn run_chain(order: &[usize], ask: impl Fn(usize) -> Result<f64, String>) -> ChainOutcome {
    let mut failures = Vec::new();
    for &i in order {
        match ask(i) {
            Ok(p) => {
                return ChainOutcome {
                    answered: Some((i, p)),
                    failures,
                };
            }
            Err(e) => failures.push((i, e)),
        }
    }
    ChainOutcome {
        answered: None,
        failures,
    }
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
    /// Branche l'assistant sur la transcription de `source`. `text` :
    /// modèles de texte et leurs clés ; `triage` : accès à chaque serveur du
    /// tri, dans l'ordre.
    pub fn start(
        source: &Source,
        settings: AssistantSettings,
        text: TextAccess,
        triage: Vec<TriageAccess>,
        events: mpsc::Sender<AssistantEvent>,
    ) -> Result<Self, String> {
        let readiness = if source.translated {
            Readiness::Settled
        } else {
            Readiness::AfterEnd {
                delay: ANTICIPATION_DELAY,
            }
        };
        let calls = shared_calls();
        let client = Arc::new(Client::with_chains(text.cards, text.ask, calls.clone()));
        let judges: Vec<Judge> = settings
            .triage
            .iter()
            .zip(
                triage
                    .into_iter()
                    .chain(std::iter::repeat_with(Default::default)),
            )
            .map(|(ep, access)| Judge {
                client: Arc::new(TriageClient::new(ep, access.key)),
                // Nom et adresse : le choix et le secours peuvent avoir le même modèle.
                model: format!("{} ({})", ep.model, ep.base_url),
                failures: 0,
                paused_until: f64::NEG_INFINITY,
                ready: access.ready,
            })
            .collect();
        let (commands, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let auto = settings.auto.then(|| {
            let mut auto = if judges.is_empty() {
                Auto::new()
            } else {
                Auto::with_triage()
            };
            // Séance reprise : ses répliques d'avant ne sont pas réexaminées
            // (sinon toutes, en retard, partiraient au tri d'un coup).
            auto.seen(&lock_transcript(&source.transcript));
            auto
        });
        let worker = Worker {
            transcript: source.transcript.clone(),
            t0: source.t0,
            auto,
            judges,
            anticipation: settings
                .solicited
                .then(|| Anticipation::new(readiness, settings.early)),
            settings,
            client,
            calls,
            events,
            in_flight: InFlight::default(),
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
    /// Serveurs du tri, dans l'ordre (choix, secours).
    judges: Vec<Judge>,
    anticipation: Option<Anticipation>,
    settings: AssistantSettings,
    client: Arc<Client>,
    calls: Arc<Mutex<DailyCalls>>,
    events: mpsc::Sender<AssistantEvent>,
    in_flight: InFlight,
}

/// Réponses « à dire » en cours. Une demande d'avance plus récente annule
/// celles que personne n'attend ; une réponse voulue, ou montrée par un appui
/// avant d'arriver, va jusqu'au bout (sinon l'écran resterait « en cours »).
#[derive(Default)]
struct InFlight(BTreeMap<u64, (bool, Arc<AtomicBool>)>);

impl InFlight {
    /// Demande `id` envoyée ; son drapeau d'annulation.
    fn asked(&mut self, id: u64, wanted: bool) -> Arc<AtomicBool> {
        for (awaited, cancel) in self.0.values() {
            if !awaited {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.0.insert(id, (wanted, cancel.clone()));
        cancel
    }

    /// Appui : la réponse `id` est à l'écran.
    fn shown(&mut self, id: u64) {
        if let Some((wanted, _)) = self.0.get_mut(&id) {
            *wanted = true;
        }
    }

    fn done(&mut self, id: u64) {
        self.0.remove(&id);
    }

    fn cancel_all(&mut self) {
        for (_, (_, cancel)) in std::mem::take(&mut self.0) {
            cancel.store(true, Ordering::Relaxed);
        }
    }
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
        self.in_flight.cancel_all();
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

    /// Chaque réplique jugée dans son fil, par les serveurs ouverts dans
    /// l'ordre ; aucun ouvert : gardée tout de suite.
    fn judge(&mut self, items: Vec<TriageItem>, now: f64, done: &mpsc::Sender<Done>) {
        let open: Vec<(usize, Arc<TriageClient>)> = self
            .judges
            .iter()
            .enumerate()
            .filter(|(_, j)| j.open(now))
            .map(|(i, j)| (i, j.client.clone()))
            .collect();
        for item in items {
            if open.is_empty() {
                if let Some(auto) = self.auto.as_mut() {
                    auto.verdict(&item.key, true);
                }
                continue;
            }
            let (open, done) = (open.clone(), done.clone());
            std::thread::spawn(move || {
                let order: Vec<usize> = open.iter().map(|(i, _)| *i).collect();
                let outcome = run_chain(&order, |i| {
                    let client = &open.iter().find(|(j, _)| *j == i).expect("serveur").1;
                    client.judge(&item.state)
                });
                let _ = done.send(Done::Triage {
                    key: item.key,
                    outcome,
                });
            });
        }
    }

    fn triaged(&mut self, key: &str, outcome: ChainOutcome, at: f64) {
        for (i, _) in &outcome.failures {
            if self.judges[*i].failed(at) {
                let model = self.judges[*i].model.clone();
                self.emit(AssistantEvent::TriagePaused { model, at });
            }
        }
        let keep = match outcome.answered {
            Some((i, p)) => {
                self.judges[i].failures = 0;
                let keep = self.judges[i].client.keeps(p);
                let relayed = i > 0;
                self.emit(AssistantEvent::Triaged {
                    keep,
                    p,
                    relayed,
                    at,
                });
                keep
            }
            None => {
                let message = outcome.failures.last().map_or_else(
                    || tr("aucun serveur", "no server", "没有服务器").to_owned(),
                    |(_, e)| e.clone(),
                );
                self.emit(AssistantEvent::TriageFailed { message, at });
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
            Action::Show(id) => {
                self.in_flight.shown(id);
                self.emit(AssistantEvent::Show { id, at });
            }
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
        let cancel = self.in_flight.asked(req.id, req.wanted);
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
            Done::Triage { key, outcome } => {
                self.triaged(&key, outcome, at);
                return;
            }
            Done::Cards { req, result } => {
                if let Some(auto) = self.auto.as_mut() {
                    match result {
                        Ok(raw) => {
                            for mut card in auto.succeeded(&req, raw) {
                                card.name =
                                    lock_transcript(&self.transcript).shown_label(&card.name);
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
                self.in_flight.done(id);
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
        let Some(main) = self.settings.main_model() else {
            return;
        };
        let today = self
            .calls
            .lock()
            .expect("appels du jour")
            .count(&main.model, unix_now());
        self.emit(AssistantEvent::Calls {
            model: main.label(),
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

/// Compte commun à toute l'application (assistant, « Tester », résumés) :
/// chacun l'enregistre sans effacer les appels des autres.
pub(crate) fn shared_calls() -> Arc<Mutex<DailyCalls>> {
    static CALLS: OnceLock<Arc<Mutex<DailyCalls>>> = OnceLock::new();
    let calls = CALLS.get_or_init(Default::default).clone();
    calls.lock().expect("appels du jour").merge(&load_calls());
    calls
}

fn load_calls() -> DailyCalls {
    calls_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub(crate) fn save_calls(calls: &DailyCalls) {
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
    fn text_models_get_their_keys_or_are_dropped() {
        let services = [ServiceConfig {
            id: "m1".into(),
            name: "Mistral".into(),
            base_url: "https://api.mistral.ai/v1".into(),
            protocol: voxbridge_core::config::TriageProtocol::Chat,
            ..ServiceConfig::default()
        }];
        let mut cfg = AssistantConfig {
            model: "ministral-14b-2512".into(),
            service: Some("m1".into()),
            backup_model: Some("gemini-3.5-flash-lite".into()),
            ..AssistantConfig::default()
        };
        let mistral = |id: &str| (id == "m1").then(|| "cle-m".to_owned());
        let s = AssistantSettings::from_config(&cfg, &services);
        // Sans clé Gemini : Mistral seul, le secours écarté.
        let (text, notes) = TextAccess::resolve(&s, None, mistral).unwrap();
        assert_eq!(
            text.ask,
            [Target {
                model: "ministral-14b-2512".into(),
                backend: Backend::OpenAi {
                    base_url: "https://api.mistral.ai/v1".into(),
                    key: "cle-m".into()
                }
            }]
        );
        assert_eq!(text.cards, text.ask);
        // Une seule remarque, pas une par mode.
        assert_eq!(notes, ["gemini-3.5-flash-lite écarté : clé Gemini absente"]);
        // Clé du service absente : Gemini prend sa place.
        let (text, notes) = TextAccess::resolve(&s, Some("cle-g"), |_| None).unwrap();
        assert_eq!(text.ask, [Target::gemini("gemini-3.5-flash-lite", "cle-g")]);
        assert_eq!(
            notes,
            ["ministral-14b-2512 écarté : aucune clé pour Mistral"]
        );
        // Plus rien pour un mode actif : pas de démarrage.
        assert_eq!(
            TextAccess::resolve(&s, None, |_| None),
            Err(
                "aucun modèle de texte pour « à dire » (ministral-14b-2512 écarté : aucune \
                 clé pour Mistral ; gemini-3.5-flash-lite écarté : clé Gemini absente)"
                    .into()
            )
        );
        // Service déclaré sans clé : il sert sans, rien n'est cherché.
        let keyless = [ServiceConfig {
            keyless: true,
            ..services[0].clone()
        }];
        let s = AssistantSettings::from_config(&cfg, &keyless);
        let never = |_: &str| -> Option<String> { panic!("aucune clé à chercher") };
        let (text, _) = TextAccess::resolve(&s, None, never).unwrap();
        assert_eq!(
            text.ask[0].backend,
            Backend::OpenAi {
                base_url: "https://api.mistral.ai/v1".into(),
                key: String::new()
            }
        );
        // Service retiré, sans secours.
        cfg.backup_model = None;
        let s = AssistantSettings::from_config(&cfg, &[]);
        assert_eq!(
            TextAccess::resolve(&s, Some("cle-g"), mistral),
            Err(
                "aucun modèle de texte pour « à dire » (modèle de texte écarté : service m1 \
                 retiré)"
                    .into()
            )
        );
    }

    #[test]
    fn settings_follow_the_configuration() {
        let mut cfg = AssistantConfig::default();
        let s = AssistantSettings::from_config(&cfg, &[]);
        assert!(s.solicited && !s.auto);
        // Sans mode auto, pas de fiche à montrer.
        assert!(!s.cards_on_screen);
        assert_eq!(s.early, EarlyPress::Wait);
        assert_eq!(s.cards.len(), 1);
        assert_eq!(s.main_model().unwrap().model, "gemini-3.5-flash-lite");
        cfg.immediate_press = true;
        cfg.backup_model = Some(cfg.model.clone());
        cfg.auto = true;
        let s = AssistantSettings::from_config(&cfg, &[]);
        assert!(s.cards_on_screen);
        assert_eq!(s.early, EarlyPress::AskNow);
        // Un secours identique au modèle choisi n'en est pas un.
        assert_eq!((s.cards.len(), s.ask.len()), (1, 1));
        // Tri : serveur d'un service ; service retiré ou tri éteint, pas de tri.
        cfg.triage.enabled = true;
        cfg.triage.service = Some("s1".into());
        cfg.triage.model = "decision".into();
        let services = [ServiceConfig {
            id: "s1".into(),
            base_url: "https://passerelle.exemple/v1".into(),
            protocol: voxbridge_core::config::TriageProtocol::Chat,
            ..ServiceConfig::default()
        }];
        let chain = AssistantSettings::from_config(&cfg, &services).triage;
        assert_eq!(chain[0].base_url, "https://passerelle.exemple/v1");
        assert!(AssistantSettings::from_config(&cfg, &[]).triage.is_empty());
        cfg.auto = false;
        assert!(
            AssistantSettings::from_config(&cfg, &services)
                .triage
                .is_empty()
        );
    }

    #[test]
    fn the_chain_stops_at_the_first_server_that_answers() {
        let primary_down = |i: usize| {
            if i == 0 {
                Err("connexion refusée".to_owned())
            } else {
                Ok(0.8)
            }
        };
        assert_eq!(
            run_chain(&[0, 1], |_| Ok(0.4)),
            ChainOutcome {
                answered: Some((0, 0.4)),
                failures: Vec::new()
            }
        );
        assert_eq!(
            run_chain(&[0, 1], primary_down),
            ChainOutcome {
                answered: Some((1, 0.8)),
                failures: vec![(0, "connexion refusée".to_owned())]
            }
        );
        // Premier en pause : seul le secours est essayé.
        assert_eq!(run_chain(&[1], primary_down).answered, Some((1, 0.8)));
        let none = run_chain(&[0, 1], |_| Err("pas de réponse en 2 s".to_owned()));
        assert_eq!((none.answered, none.failures.len()), (None, 2));
    }

    #[test]
    fn a_server_is_skipped_for_a_minute_after_three_failures() {
        let ep = voxbridge_core::config::TriageConfig::local()
            .endpoint(&[])
            .unwrap();
        let mut j = Judge {
            client: Arc::new(TriageClient::new(&ep, None)),
            model: ep.model.clone(),
            failures: 0,
            paused_until: f64::NEG_INFINITY,
            ready: None,
        };
        assert!(j.open(0.0));
        assert!(!j.failed(1.0) && !j.failed(2.0));
        assert!(j.failed(3.0));
        assert!(!j.open(62.9) && j.open(63.0));
        // Le compte repart de zéro après la pause.
        assert!(!j.failed(64.0));
    }

    #[test]
    fn a_loading_server_is_skipped_without_counting_failures() {
        let ep = voxbridge_core::config::TriageConfig::local()
            .endpoint(&[])
            .unwrap();
        let ready = Arc::new(AtomicBool::new(false));
        let j = Judge {
            client: Arc::new(TriageClient::new(&ep, None)),
            model: ep.model.clone(),
            failures: 0,
            paused_until: f64::NEG_INFINITY,
            ready: Some(ready.clone()),
        };
        assert!(!j.open(0.0));
        assert_eq!(j.failures, 0);
        ready.store(true, Ordering::Relaxed);
        assert!(j.open(0.0));
    }

    #[test]
    fn an_answer_shown_before_it_arrives_is_not_cancelled() {
        let mut f = InFlight::default();
        // Calcul d'avance, puis appui avant la réponse : elle est à l'écran.
        let shown = f.asked(0, false);
        f.shown(0);
        // L'interlocuteur reparle : nouveau calcul d'avance.
        let next = f.asked(1, false);
        assert!(!shown.load(Ordering::Relaxed));
        // Celui-là, personne ne l'attend : le suivant l'annule.
        let last = f.asked(2, false);
        assert!(next.load(Ordering::Relaxed));
        assert!(!shown.load(Ordering::Relaxed));
        // Réponse arrivée : sortie de la liste ; l'arrêt annule le reste.
        f.done(0);
        f.cancel_all();
        assert!(!shown.load(Ordering::Relaxed) && last.load(Ordering::Relaxed));
    }
}
