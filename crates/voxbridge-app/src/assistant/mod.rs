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
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use voxbridge_core::assistant::{
    Action, Anticipation, AskRequest, Auto, AutoStep, Card, CardsRequest, EarlyPress, RawCard,
    Reply, TriageItem, with_context,
};
use voxbridge_core::config::{
    AssistantConfig, DecisionEndpoint, EndpointError, ServiceConfig, TextEndpoint, TriageProtocol,
    shown_model,
};
use voxbridge_core::quota::DailyCalls;
use voxbridge_core::sync::LockExt as _;
use voxbridge_gemini::assist::{Backend, Client, Target};
use voxbridge_gemini::models;
use voxbridge_gemini::text::TextError;

use crate::guarded::guarded;
use crate::i18n::tr;
use crate::seance::{Access, SharedTranscript, lock_transcript};
use crate::secrets::{KeyId, KeyRead, key_for};
use triage::TriageClient;

/// Passage du fil de l'assistant.
const TICK: Duration = Duration::from_millis(100);

/// Tri : échecs de suite avant une pause, et sa durée ; pendant la pause,
/// toutes les répliques sont gardées (comme sans tri). Provisoire.
const TRIAGE_FAILURES: u32 = 3;
const TRIAGE_PAUSE: f64 = 60.0;

/// Réglages d'une session de l'assistant.
#[derive(Debug, Clone, PartialEq)]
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
    /// `services` : les services déclarés (serveur du tri).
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
    /// Clés dont cette session se sert, chacune une fois : celles des modèles
    /// de texte des modes choisis, et du tri.
    pub fn key_ids(&self) -> Vec<KeyId> {
        let text = [(self.auto, &self.cards), (self.solicited, &self.ask)];
        let text = text
            .into_iter()
            .filter(|(used, _)| *used)
            .flat_map(|(_, chain)| chain.iter().flatten())
            .filter_map(|ep| match &ep.service {
                None => Some(KeyId::Gemini),
                Some(s) => (!s.keyless).then(|| KeyId::Service(s.id.clone())),
            });
        let mut ids: Vec<KeyId> = Vec::new();
        for id in text.chain(triage_key_ids(&self.triage)) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }
}

/// Clés dont le tri se sert : celles de ses services aussi quand ils s'en
/// passent au besoin (System One).
pub fn triage_key_ids(servers: &[DecisionEndpoint]) -> Vec<KeyId> {
    let services = servers
        .iter()
        .filter(|s| !s.keyless)
        .filter_map(|s| s.service.clone())
        .map(KeyId::Service);
    std::iter::once(KeyId::Triage).chain(services).collect()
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
        keys: &impl Fn(&KeyId) -> KeyRead,
    ) -> Result<(Self, Vec<String>), String> {
        let mut notes: Vec<String> = Vec::new();
        // Les modèles d'un mode éteint ne servent pas : aucune remarque sur eux.
        let mut of_mode = |on: bool, chain| match on {
            true => Self::usable(chain, keys, &mut notes),
            false => Vec::new(),
        };
        let cards = of_mode(settings.auto, &settings.cards);
        let ask = of_mode(settings.solicited, &settings.ask);
        let empty = |mode: &str| {
            let why = if notes.is_empty() {
                tr!("assistant.none_chosen").to_owned()
            } else {
                notes.join(tr!("common.semicolon"))
            };
            tr!("assistant.no_text_model_for")
        };
        if settings.auto && cards.is_empty() {
            return Err(empty(tr!("assistant.cards")));
        }
        if settings.solicited && ask.is_empty() {
            return Err(empty(tr!("assistant.what_to_say")));
        }
        Ok((Self { cards, ask }, notes))
    }

    /// Modèle dont on compte les appels du jour : celui de « à dire » en mode
    /// sollicité, sinon celui des fiches. Un modèle écarté n'y est pas : on
    /// compte celui qui répond à sa place.
    pub fn counted(&self) -> Option<&Target> {
        self.ask.first().or(self.cards.first())
    }

    /// Modèles de `chain` qui peuvent servir ; pourquoi les autres sont
    /// écartés s'ajoute à `notes`, une fois chaque raison.
    pub fn usable(
        chain: &[Result<TextEndpoint, EndpointError>],
        keys: &impl Fn(&KeyId) -> KeyRead,
        notes: &mut Vec<String>,
    ) -> Vec<Target> {
        let mut found = Vec::new();
        for ep in chain {
            let why = match ep {
                Err(e) => tr!("common.text_model_set_aside"),
                Ok(ep) => match Self::target(ep, keys) {
                    Ok(target) => {
                        found.push(target);
                        continue;
                    }
                    Err(why) => why,
                },
            };
            if !notes.contains(&why) {
                notes.push(why);
            }
        }
        found
    }

    /// `ep` avec sa clé (celle de Gemini, ou celle de son service), ou
    /// pourquoi il est écarté.
    pub fn target(ep: &TextEndpoint, keys: &impl Fn(&KeyId) -> KeyRead) -> Result<Target, String> {
        match &ep.service {
            None => {
                let key = key_for("Gemini", false, || keys(&KeyId::Gemini))?;
                Ok(Target::gemini(&ep.model, &key).named(models::label(&ep.model)))
            }
            Some(s) => {
                let id = KeyId::Service(s.id.clone());
                let key = key_for(&s.name, s.keyless, || keys(&id))?;
                let base_url = s.base_url.clone();
                Ok(Target {
                    model: ep.model.clone(),
                    name: s.label(&ep.model),
                    backend: if s.protocol == TriageProtocol::Anthropic {
                        Backend::Anthropic { base_url, key }
                    } else {
                        Backend::OpenAi { base_url, key }
                    },
                })
            }
        }
    }
}

/// Ce que publie l'assistant (horloge de la transcription, en secondes).
#[derive(Debug, Clone, PartialEq)]
pub enum AssistantEvent {
    /// Demande de fiches réussie, avec ou sans fiche à la suite.
    CardsDone { at: f64 },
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
    /// Modèle principal, dont les appels du jour sont montrés.
    Counted(Counted),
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
/// Arrêté (`stop`), l'assistant n'envoie plus rien : l'arrêt du serveur de cet
/// ordinateur ne fait pas partir la réplique au relais.
fn run_chain(
    order: &[usize],
    stop: &AtomicBool,
    ask: impl Fn(usize) -> Result<f64, String>,
) -> ChainOutcome {
    let mut failures = Vec::new();
    for &i in order {
        if stop.load(Ordering::Relaxed) {
            break;
        }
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

/// Assistant en cours : son fil.
pub struct Assistant {
    commands: mpsc::Sender<Command>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Assistant {
    /// Branche l'assistant sur la séance : ce qu'y écrivent la Conversation
    /// et les traductions. `text` : modèles de texte et leurs clés ;
    /// `triage` : accès à chaque serveur du tri, dans l'ordre.
    pub fn start(
        seance: &Access,
        settings: AssistantSettings,
        text: TextAccess,
        triage: Vec<TriageAccess>,
        events: mpsc::Sender<AssistantEvent>,
    ) -> Result<Self, String> {
        let calls = shared_calls();
        let counted = text.counted().map(|t| Counted {
            model: t.model.clone(),
            name: t.name.clone(),
        });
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
                model: format!("{} ({})", shown_model(&ep.model), ep.base_url),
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
            auto.seen(&lock_transcript(&seance.transcript()));
            auto
        });
        let worker = Worker {
            transcript: seance.transcript(),
            t0: seance.t0(),
            auto,
            judges,
            anticipation: settings
                .solicited
                .then(|| Anticipation::new(settings.early)),
            settings,
            client,
            calls,
            counted,
            events,
            in_flight: InFlight::default(),
            stop: stop.clone(),
        };
        let join = std::thread::Builder::new()
            .name("assistant".into())
            .spawn(move || worker.run(&rx))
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

    /// Son fil a fini sans qu'on l'arrête : il a planté.
    fn ended(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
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
    /// [`TextAccess::counted`].
    counted: Option<Counted>,
    events: mpsc::Sender<AssistantEvent>,
    in_flight: InFlight,
    /// Assistant arrêté : ce qui attend son tour ne part plus.
    stop: Arc<AtomicBool>,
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

    /// Demande `id` finie ; vrai si quelqu'un l'attendait.
    fn done(&mut self, id: u64) -> bool {
        self.0.remove(&id).is_some_and(|(wanted, _)| wanted)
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

    fn run(mut self, commands: &mpsc::Receiver<Command>) {
        let (done_tx, done_rx) = mpsc::channel();
        if let Some(counted) = self.counted.take() {
            self.emit(AssistantEvent::Counted(counted));
        }
        while !self.stop.load(Ordering::Relaxed) {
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
            let (open, stop, done) = (open.clone(), self.stop.clone(), done.clone());
            std::thread::spawn(move || {
                let order: Vec<usize> = open.iter().map(|(i, _)| *i).collect();
                let outcome = run_chain(&order, &stop, |i| {
                    let client = &open.iter().find(|(j, _)| *j == i).expect("serveur").1;
                    guarded(|| client.judge(&item.state))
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
                let message = outcome
                    .failures
                    .last()
                    .map_or_else(|| tr!("assistant.no_server").to_owned(), |(_, e)| e.clone());
                self.emit(AssistantEvent::TriageFailed { message, at });
                true
            }
        };
        if let Some(auto) = self.auto.as_mut() {
            auto.verdict(key, keep);
        }
    }

    fn cards_done(&mut self, req: &CardsRequest, result: Result<Vec<RawCard>, TextError>, at: f64) {
        let Some(auto) = self.auto.as_mut() else {
            return;
        };
        match result {
            Ok(raw) => {
                let cards = auto.succeeded(req, raw);
                self.emit(AssistantEvent::CardsDone { at });
                for card in cards {
                    self.emit(AssistantEvent::Card { card, at });
                }
            }
            // L'assistant s'arrête : rien à signaler.
            Err(TextError::Cancelled) => {}
            Err(e) => {
                match e.cause() {
                    TextError::Declined => auto.declined(req, at),
                    _ => auto.failed(at),
                }
                let message = e.to_string();
                self.emit(AssistantEvent::CardsFailed { message, at });
            }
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
        let (done, stop) = (done.clone(), self.stop.clone());
        std::thread::spawn(move || {
            let result = guarded(|| client.cards(&prompt, &stop));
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
            let result = guarded(|| {
                client.ask(&prompt, &cancel, &mut |piece| {
                    let _ = events.send(AssistantEvent::Piece {
                        id,
                        piece: piece.to_owned(),
                        at: t0.elapsed().as_secs_f64(),
                    });
                })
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
            Done::Cards { req, result } => self.cards_done(&req, result, at),
            Done::Ask { id, result } => {
                let wanted = self.in_flight.done(id);
                if let Some(a) = self.anticipation.as_mut() {
                    match result {
                        Ok(text) => {
                            a.answered(id);
                            let _ = self.events.send(AssistantEvent::Answered { id, text, at });
                        }
                        // Annulée parce que dépassée : rien à signaler.
                        Err(TextError::Cancelled) => {}
                        Err(e) => {
                            match e.cause() {
                                TextError::Declined => a.declined(id, at, wanted),
                                _ => a.failed(id, at, wanted),
                            }
                            let message = e.to_string();
                            let _ =
                                self.events
                                    .send(AssistantEvent::AnswerFailed { id, message, at });
                        }
                    }
                }
            }
        }
        save_calls(&self.calls);
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Appels du jour, gardés dans `~/.local/state/voxbridge/assistant-calls.json`.
fn calls_path() -> Option<PathBuf> {
    // Les essais ne lisent ni n'écrivent le compte de l'utilisateur.
    if cfg!(test) {
        return None;
    }
    voxbridge_paths::state_file("assistant-calls.json")
}

/// Compte commun à toute l'application (assistant, « Tester », résumés,
/// correction de la dictée) :
/// chacun l'enregistre sans effacer les appels des autres.
pub(crate) fn shared_calls() -> Arc<Mutex<DailyCalls>> {
    CALLS.locked().merge(&load_calls());
    CALLS.clone()
}

static CALLS: LazyLock<Arc<Mutex<DailyCalls>>> = LazyLock::new(Default::default);

/// Modèle dont les appels du jour sont montrés.
#[derive(Debug, Clone, PartialEq)]
pub struct Counted {
    model: String,
    /// Affiché, avec son service s'il n'est pas Gemini.
    pub name: String,
}

impl Counted {
    /// Ses appels du jour en ce moment (échecs compris), d'où qu'ils viennent
    /// dans l'application : le compte repart de zéro avec le quota.
    pub fn today(&self) -> u32 {
        CALLS.locked().count(&self.model, unix_now())
    }
}

fn load_calls() -> DailyCalls {
    calls_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Compte et garde un appel fait hors du client de l'assistant.
pub(crate) fn count_call(model: &str) {
    let calls = shared_calls();
    calls.locked().record(model, unix_now());
    save_calls(&calls);
}

/// Garde les comptes du jour, sans les tenir pendant que le disque écrit : la
/// page les relit à chaque image.
pub(crate) fn save_calls(calls: &Mutex<DailyCalls>) {
    /// Une écriture à la fois, la dernière avec les derniers comptes.
    static WRITING: Mutex<()> = Mutex::new(());
    let Some(path) = calls_path() else {
        return;
    };
    let _one = WRITING.locked();
    let Ok(text) = serde_json::to_string(&*calls.locked()) else {
        return;
    };
    // Un compte non gardé ne fait que repartir de plus bas.
    let _ = voxbridge_paths::write_atomic(&path, text.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chaque mode a ses clés ; la clé facultative d'un serveur System One est
    /// lue comme les autres, un service déclaré sans clé n'en fait rien lire.
    #[test]
    fn every_key_of_a_session_is_known() {
        let service = |id: &str, keyless| ServiceConfig {
            id: id.into(),
            base_url: "https://exemple.org/v1".into(),
            keyless,
            ..ServiceConfig::default()
        };
        let services = [service("un", false), service("sans", true)];
        let server = |service: Option<&str>, keyless| DecisionEndpoint {
            protocol: TriageProtocol::SystemOne,
            base_url: String::new(),
            model: String::new(),
            threshold: 50,
            service: service.map(str::to_owned),
            keyless,
        };
        let mut s = AssistantSettings {
            triage: vec![
                server(Some("un"), false),
                server(Some("sans"), true),
                server(None, false),
            ],
            ..AssistantSettings::from_config(
                &AssistantConfig {
                    auto: true,
                    solicited: false,
                    per_mode: true,
                    model: "m".into(),
                    service: Some("sans".into()),
                    ask_model: "gemini-3.5-flash-lite".into(),
                    ..AssistantConfig::default()
                },
                &services,
            )
        };
        let one = KeyId::Service("un".into());
        assert_eq!(triage_key_ids(&s.triage), [KeyId::Triage, one.clone()]);
        // Les fiches se passent de clé ; « à dire » n'est pas demandé.
        assert_eq!(s.key_ids(), [KeyId::Triage, one.clone()]);
        s.solicited = true;
        assert_eq!(s.key_ids(), [KeyId::Gemini, KeyId::Triage, one]);
    }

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
        let mistral = |id: &KeyId| {
            let known = id == &KeyId::Service("m1".into());
            Ok(known.then(|| "cle-m".to_owned()))
        };
        let gemini = |id: &KeyId| Ok((id == &KeyId::Gemini).then(|| "cle-g".to_owned()));
        let s = AssistantSettings::from_config(&cfg, &services);
        // Sans clé Gemini : Mistral seul, le secours écarté.
        let (text, notes) = TextAccess::resolve(&s, &mistral).unwrap();
        assert_eq!(
            text.ask,
            [Target {
                name: "ministral-14b-2512 · Mistral".into(),
                model: "ministral-14b-2512".into(),
                backend: Backend::OpenAi {
                    base_url: "https://api.mistral.ai/v1".into(),
                    key: "cle-m".into()
                }
            }]
        );
        // Sans mode auto, pas de modèle pour les fiches.
        assert_eq!(text.cards, []);
        assert_eq!(notes, ["Gemini non utilisé\u{a0}: sa clé manque"]);
        // Clé du service absente : Gemini prend sa place.
        let (text, notes) = TextAccess::resolve(&s, &gemini).unwrap();
        assert_eq!(
            text.ask,
            [Target::gemini("gemini-3.5-flash-lite", "cle-g").named("Gemini 3.5 Flash Lite")]
        );
        assert_eq!(notes, ["Mistral non utilisé\u{a0}: sa clé manque"]);
        // Ses appels sont ceux que la page compte, sous son nom affiché.
        assert_eq!(text.counted().unwrap().name, "Gemini 3.5 Flash Lite");
        // « À dire » éteint : aucune remarque sur ses modèles.
        let auto_only = AssistantSettings {
            auto: true,
            solicited: false,
            cards: vec![s.ask[1].clone()],
            ..s.clone()
        };
        let (text, notes) = TextAccess::resolve(&auto_only, &gemini).unwrap();
        assert_eq!((text.ask.len(), notes.len()), (0, 0));
        assert_eq!(text.counted(), text.cards.first());
        // Plus rien pour un mode actif : pas de démarrage.
        assert_eq!(
            TextAccess::resolve(&s, &|_| Ok(None)),
            Err(
                "aucun modèle de texte pour «\u{a0}à dire\u{a0}» (Mistral non utilisé\u{a0}: sa clé manque\u{a0}; \
                 Gemini non utilisé\u{a0}: sa clé manque)"
                    .into()
            )
        );
        // Un trousseau qui ne se lit pas n'est pas une clé qui manque.
        let locked = |_: &KeyId| -> KeyRead { Err("verrouillé".into()) };
        let why = TextAccess::resolve(&s, &locked).unwrap_err();
        assert!(why.contains("Mistral : verrouillé"), "{why}");
        assert!(!why.contains("manque"), "{why}");
        // Service déclaré sans clé : il sert sans, rien n'est cherché.
        let keyless = [ServiceConfig {
            keyless: true,
            ..services[0].clone()
        }];
        let s = AssistantSettings::from_config(&cfg, &keyless);
        let gemini_only = |id: &KeyId| match id {
            KeyId::Gemini => Ok(None),
            _ => panic!("aucune clé à chercher"),
        };
        let (text, _) = TextAccess::resolve(&s, &gemini_only).unwrap();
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
            TextAccess::resolve(&s, &gemini),
            Err(
                "aucun modèle de texte pour «\u{a0}à dire\u{a0}» (modèle de texte écarté\u{a0}: \
                 service retiré)"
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
        assert_eq!(s.ask[0].as_ref().unwrap().model, "gemini-3.5-flash-lite");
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
        let run_chain = |order: &[usize], ask: &dyn Fn(usize) -> Result<f64, String>| {
            super::run_chain(order, &AtomicBool::new(false), ask)
        };
        assert_eq!(
            run_chain(&[0, 1], &|_| Ok(0.4)),
            ChainOutcome {
                answered: Some((0, 0.4)),
                failures: Vec::new()
            }
        );
        assert_eq!(
            run_chain(&[0, 1], &primary_down),
            ChainOutcome {
                answered: Some((1, 0.8)),
                failures: vec![(0, "connexion refusée".to_owned())]
            }
        );
        // Premier en pause : seul le secours est essayé.
        assert_eq!(run_chain(&[1], &primary_down).answered, Some((1, 0.8)));
        let none = run_chain(&[0, 1], &|_| Err("pas de réponse en 2 s".to_owned()));
        assert_eq!((none.answered, none.failures.len()), (None, 2));
    }

    /// Arrêté pendant un jugement : le serveur de cet ordinateur s'arrête, et
    /// la réplique ne part pas pour autant au relais, peut-être en ligne.
    #[test]
    fn a_stopped_assistant_does_not_go_on_to_the_relay() {
        let stop = AtomicBool::new(false);
        let outcome = run_chain(&[0, 1], &stop, |i| {
            assert_eq!(i, 0, "relais appelé après l'arrêt");
            stop.store(true, Ordering::Relaxed);
            Err("connexion coupée".to_owned())
        });
        assert_eq!((outcome.answered, outcome.failures.len()), (None, 1));
    }

    /// Fiches annulées par l'arrêt : l'écran ne garde pas « demande annulée »
    /// comme dernier échec ; une vraie panne se dit.
    #[test]
    fn cards_cancelled_by_the_stop_are_not_a_failure() {
        let (events, received) = mpsc::channel();
        let calls = Arc::new(Mutex::new(DailyCalls::default()));
        let mut worker = Worker {
            transcript: Arc::default(),
            t0: Instant::now(),
            auto: Some(Auto::new()),
            judges: Vec::new(),
            anticipation: None,
            settings: AssistantSettings::from_config(&AssistantConfig::default(), &[]),
            client: Arc::new(Client::with_chains(Vec::new(), Vec::new(), calls.clone())),
            calls,
            counted: None,
            events,
            in_flight: InFlight::default(),
            stop: Arc::default(),
        };
        let req = CardsRequest::default();
        worker.cards_done(&req, Err(TextError::Cancelled), 1.0);
        assert!(received.try_recv().is_err());
        worker.cards_done(&req, Err(TextError::Network("coupé".into())), 2.0);
        assert!(matches!(
            received.try_recv(),
            Ok(AssistantEvent::CardsFailed { .. })
        ));
    }

    /// La dictée, un résumé ou « Tester » se servent du même modèle : le nombre
    /// montré les compte, sans attendre l'assistant.
    #[test]
    fn calls_made_elsewhere_are_shown() {
        let counted = Counted {
            model: "modèle compté".into(),
            name: "Modèle".into(),
        };
        assert_eq!(counted.today(), 0);
        count_call("modèle compté");
        assert_eq!(counted.today(), 1);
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
        assert!(f.done(0) && !f.done(0));
        f.cancel_all();
        assert!(!shown.load(Ordering::Relaxed) && last.load(Ordering::Relaxed));
    }
}
