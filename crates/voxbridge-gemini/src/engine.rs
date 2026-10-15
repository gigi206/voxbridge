//! Moteur Gemini derrière l'interface commune : un thread avec un runtime
//! tokio pilote les connexions selon [`Reconnector`] (rotation pendant une
//! pause avec drainage de l'ancienne connexion, reprise de session, backoff,
//! watchdog).

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use voxbridge_core::config::{EngineKind, Lang, Side};
use voxbridge_core::engine::{
    EngineError, EngineEvent, EngineIo, SessionControl, TranscriptKind, TranslationEngine,
};
use voxbridge_core::gapfill::InputGapFiller;
use voxbridge_core::latency::LatencyTap;
use voxbridge_core::pcm;
use voxbridge_core::vad::rms_dbfs;
use voxbridge_core::voice::ConsumerWatch;

use crate::protocol::{self, Compression, ServerContent, ServerMessage, SetupParams};
use crate::reconnect::{
    Action, ConnId, DrainEnd, Event, ReconnectConfig, Reconnector, RotationReport,
};
use crate::session::{self, ConnectError};

const INPUT_RATE: u32 = 16_000;
const OUTPUT_RATE: u32 = 24_000;
/// 100 ms à 16 kHz, taille recommandée par la documentation.
const CHUNK: usize = 1_600;
/// Audio gardé pendant une reconnexion : 2 s.
const BACKLOG_MAX: usize = 20;
/// Messages en attente d'envoi par connexion avant de jeter.
const WRITER_QUEUE: usize = 64;
const PING_PERIOD: Duration = Duration::from_secs(15);
/// Entrée muette depuis ce délai : du silence est envoyé à sa place.
const INPUT_GRACE: Duration = Duration::from_millis(300);
/// Bloc de sortie (250 ms, sonde J4) au-dessus de ce niveau : de la voix.
const VOICE_DBFS: f32 = -45.0;
/// Bloc de sortie sous ce niveau : du silence (le serveur envoie ~−70 dBFS).
const SILENT_DBFS: f32 = -55.0;
/// Au-delà de 800 ms en attente (normalement 300 à 730 ms, sonde J4), les
/// blocs silencieux sont jetés : la latence ajoutée par un drainage ou une
/// dérive d'horloge se résorbe pendant les pauses, sans couper de parole.
const HIGH_WATER_MS: usize = 800;
/// Remplissage maximal du ring de sortie : sous le plafond du tampon de
/// lecture (1 500 ms), qui jetterait sinon de la parole ; le surplus attend
/// dans `out_queue` (vu en J4 : 2,9 s de parole jetées après des rotations).
const FEED_MAX_MS: usize = 1_200;
/// Sortie retenue pendant un drainage : 16 s au plus.
const HELD_MAX: usize = 64;
/// Rien ne sort du ring depuis ce délai : personne n'écoute la sortie (aucune
/// appli n'utilise le micro traduit). Plus rien n'est mis en attente, sinon un
/// auditeur branché plus tard recevrait toute la parole accumulée (vu en J4).
const NO_CONSUMER: Duration = Duration::from_secs(1);

/// Panne simulée sur la première connexion (crochet de développement).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Après ce délai, les messages du serveur ne sont plus transmis (connexion figée).
    Stall(Duration),
    /// Après ce délai, la connexion est coupée sans trame de fermeture.
    Drop(Duration),
}

impl Fault {
    /// `stall:30` ou `drop:30` (secondes).
    pub fn parse(spec: &str) -> Option<Self> {
        let (kind, secs) = spec.split_once(':')?;
        let after = Duration::from_secs(secs.trim().parse().ok()?);
        match kind.trim() {
            "stall" => Some(Fault::Stall(after)),
            "drop" => Some(Fault::Drop(after)),
            _ => None,
        }
    }
}

pub struct GeminiEngine {
    pub api_key: String,
    pub model: String,
    pub target_language: String,
    pub echo_target_language: bool,
    /// Sans compression, une session audio est limitée à 15 min, reprises
    /// comprises (documentation Live API) ; acceptée par le modèle (sonde J4).
    pub context_window_compression: Option<Compression>,
    pub reconnect: ReconnectConfig,
    pub fault: Option<Fault>,
}

impl TranslationEngine for GeminiEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Gemini
    }

    fn start(
        self: Box<Self>,
        io: EngineIo,
        events: Sender<EngineEvent>,
    ) -> Result<Box<dyn SessionControl>, EngineError> {
        let (stop_tx, stop_rx) = watch::channel(false);
        let join = std::thread::Builder::new()
            .name(format!("gemini-{}", io.side))
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime tokio");
                runtime.block_on(drive(*self, io, events, stop_rx));
            })
            .map_err(|e| EngineError::Start(e.to_string()))?;
        Ok(Box::new(GeminiSession {
            stop: stop_tx,
            join: Some(join),
        }))
    }
}

struct GeminiSession {
    stop: watch::Sender<bool>,
    join: Option<JoinHandle<()>>,
}

impl SessionControl for GeminiSession {
    fn stop(mut self: Box<Self>) {
        let _ = self.stop.send(true);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

enum ConnEvent {
    Message(Box<ServerMessage>),
    Closed { reason: String },
    Failed { status: Option<u16>, error: String },
}

struct Driver {
    engine: GeminiEngine,
    side: Side,
    io: EngineIo,
    events: Sender<EngineEvent>,
    reconnector: Reconnector,
    writers: HashMap<ConnId, mpsc::Sender<Message>>,
    route: Option<ConnId>,
    backlog: VecDeque<String>,
    pending: Vec<f32>,
    conn_tx: mpsc::Sender<(ConnId, ConnEvent)>,
    tap: LatencyTap,
    dropped_chunks: u64,
    connected_once: bool,
    /// Ancienne connexion en cours de drainage : c'est sa sortie qui est jouée.
    draining: Option<ConnId>,
    /// Sortie de la connexion active retenue pendant le drainage.
    held: VecDeque<Vec<f32>>,
    /// Blocs audio reçus de la connexion drainée (diagnostic des rotations).
    drain_audio: usize,
    /// Dernier message reçu de chaque connexion ouverte.
    last_message: HashMap<ConnId, Instant>,
    held_dropped: usize,
    /// Bloc de 100 ms de silence, pour les connexions en attente ou drainées.
    silence_msg: String,
    gap: InputGapFiller,
    input_seen: bool,
    /// Échantillons de silence jetés au-dessus de `HIGH_WATER_MS`.
    dropped_silence: u64,
    /// Audio à jouer qui ne tient pas encore dans le ring (`FEED_MAX_MS`).
    out_queue: VecDeque<Vec<f32>>,
    queued: usize,
    consumer: ConsumerWatch,
    /// Échantillons de sortie jetés faute d'auditeur.
    unheard: u64,
}

impl Driver {
    fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    fn handle(&mut self, event: Event) {
        let actions = self.reconnector.handle(event, Instant::now());
        for action in actions {
            match action {
                Action::Open {
                    conn,
                    resume_handle,
                } => {
                    let (tx, rx) = mpsc::channel(WRITER_QUEUE);
                    self.writers.insert(conn, tx);
                    let params = SetupParams {
                        model: self.engine.model.clone(),
                        target_language_code: self.engine.target_language.clone(),
                        echo_target_language: self.engine.echo_target_language,
                        session_resumption: true,
                        resume_handle,
                        context_window_compression: self.engine.context_window_compression,
                    };
                    tokio::spawn(run_connection(
                        conn,
                        self.engine.api_key.clone(),
                        params,
                        rx,
                        self.conn_tx.clone(),
                        self.engine.fault.filter(|_| conn == 0),
                    ));
                }
                Action::Close { conn } => {
                    // Fermer le canal demande à la tâche de fermer le WebSocket.
                    self.writers.remove(&conn);
                    if self.route == Some(conn) {
                        self.route = None;
                    }
                }
                Action::Drain { conn } => {
                    self.draining = Some(conn);
                    self.drain_audio = 0;
                }
                Action::EndDrain { conn, report } => self.end_drain(conn, report),
                Action::RouteAudio { conn } => {
                    self.route = Some(conn);
                    if !self.connected_once {
                        // Audio accumulé avant la première connexion : périmé.
                        self.connected_once = true;
                        self.backlog.clear();
                    }
                    // Après une coupure, l'audio gardé est envoyé pour ne rien perdre.
                    while let Some(msg) = self.backlog.pop_front() {
                        self.send_audio(msg);
                    }
                }
                Action::Status(status) => self.emit(EngineEvent::Status {
                    side: self.side,
                    status,
                }),
            }
        }
    }

    fn send_audio(&mut self, msg: String) {
        match self.route.and_then(|c| self.writers.get(&c)) {
            Some(tx) => {
                if tx.try_send(Message::text(msg)).is_err() {
                    self.dropped_chunks += 1;
                }
            }
            None => {
                if self.backlog.len() == BACKLOG_MAX {
                    self.backlog.pop_front();
                    self.dropped_chunks += 1;
                }
                self.backlog.push_back(msg);
            }
        }
    }

    /// Toutes les 100 ms : envoie tous les blocs complets disponibles.
    fn on_tick(&mut self) {
        let now = Instant::now();
        let available = self.io.input.slots();
        if available > 0
            && let Ok(chunk) = self.io.input.read_chunk(available)
        {
            let (a, b) = chunk.as_slices();
            self.pending.extend_from_slice(a);
            self.pending.extend_from_slice(b);
            chunk.commit_all();
            if self.gap.is_filling() && self.input_seen {
                self.notice("entrée rétablie".into());
            }
            self.gap.on_input(now);
            self.input_seen = true;
        }
        let was_filling = self.gap.is_filling();
        let due = self.gap.due(now);
        if due > 0 {
            // Avant le premier audio (branchement en cours), rien d'anormal.
            if !was_filling && self.input_seen {
                self.notice("entrée muette : du silence est envoyé à sa place".into());
            }
            self.pending.resize(self.pending.len() + due, 0.0);
        }
        while self.pending.len() >= CHUNK {
            let block: Vec<f32> = self.pending.drain(..CHUNK).collect();
            let speech = self.tap.input(&block, now);
            self.handle(Event::AudioSent { speech });
            self.send_audio(protocol::audio_message(&block));
        }
        self.watch_consumer(now);
        self.feed_output();
        // La connexion suivante (prête) et l'ancienne (drainée) reçoivent du
        // silence au rythme réel.
        for conn in self.reconnector.silence_targets() {
            if let Some(tx) = self.writers.get(&conn) {
                let _ = tx.try_send(Message::text(self.silence_msg.clone()));
            }
        }
        self.handle(Event::Tick);
        if let Some(event) = self.tap.levels(now) {
            self.emit(event);
        }
    }

    fn notice(&self, message: String) {
        self.emit(EngineEvent::Notice {
            side: self.side,
            message,
        });
    }

    /// Personne ne lit le ring : la file est vidée et plus rien n'y attend
    /// (voir `play`). Au retour d'un auditeur, le tampon de lecture vide le
    /// ring (contenu périmé) : la sortie repart sur de l'audio frais.
    fn watch_consumer(&mut self, now: Instant) {
        let (consumed, buffered) = (self.io.output.consumed(), self.io.output.buffered());
        match self.consumer.update(consumed, buffered, now) {
            Some(true) => {
                self.unheard += self.queued as u64;
                self.out_queue.clear();
                self.queued = 0;
                let hint = match self.side {
                    Side::Outgoing => "aucune appli n'utilise le micro traduit ?",
                    Side::Incoming => "sortie audio indisponible ?",
                };
                self.notice(format!(
                    "sortie non lue ({hint}) : la traduction n'est pas mise en attente"
                ));
            }
            Some(false) => self.notice("sortie de nouveau lue".into()),
            None => {}
        }
    }

    /// Joue un bloc traduit ; un bloc silencieux est jeté si le tampon est
    /// déjà bien rempli.
    fn play(&mut self, samples: Vec<f32>) {
        // Avant tout abandon : la fin de la traduction doit être vue (latence).
        if let Some(event) = self.tap.output(&samples, Instant::now()) {
            self.emit(event);
        }
        let high_water = OUTPUT_RATE as usize * HIGH_WATER_MS / 1000;
        let waiting = self.io.output.buffered() + self.queued;
        if rms_dbfs(&samples) < SILENT_DBFS && waiting >= high_water {
            self.dropped_silence += samples.len() as u64;
            return;
        }
        self.queued += samples.len();
        self.out_queue.push_back(samples);
        self.feed_output();
        if self.consumer.is_absent() {
            // Personne ne lit : rien n'attend hors du ring. Le ring, lui, reste
            // alimenté jusqu'à `FEED_MAX_MS` : une lecture en pré-remplissage
            // (qui ne consomme rien sous 300 ms) peut toujours redémarrer après
            // un silence du serveur de plus de `NO_CONSUMER`.
            self.unheard += self.queued as u64;
            self.out_queue.clear();
            self.queued = 0;
        }
    }

    /// Passe la file de sortie au ring tant qu'il reste sous `FEED_MAX_MS`.
    fn feed_output(&mut self) {
        let feed_max = OUTPUT_RATE as usize * FEED_MAX_MS / 1000;
        while let Some(front) = self.out_queue.front()
            && self.io.output.buffered() + front.len() <= feed_max
        {
            let mut block = self.out_queue.pop_front().expect("front() existe");
            self.queued -= block.len();
            self.io.output.write(&mut block);
        }
    }

    /// Fin du drainage : la sortie retenue de la nouvelle connexion est jouée,
    /// sans son silence de tête (sa latence de démarrage).
    fn end_drain(&mut self, conn: ConnId, report: RotationReport) {
        self.draining = None;
        // Une connexion drainée qui n'envoie plus rien est figée, pas tue : à
        // distinguer avant de changer la règle de fin du drainage (essai 4 de J4).
        let silent_for = self
            .last_message
            .get(&conn)
            .map_or("?".to_owned(), |t| t.elapsed().as_millis().to_string());
        let ms = |samples: usize| samples * 1000 / OUTPUT_RATE as usize;
        let held: usize = self.held.iter().map(Vec::len).sum();
        let mut skipped = 0;
        while self.held.front().is_some_and(|b| rms_dbfs(b) < SILENT_DBFS) {
            skipped += self.held.pop_front().map_or(0, |b| b.len());
        }
        while let Some(block) = self.held.pop_front() {
            self.play(block);
        }
        let lost = std::mem::take(&mut self.held_dropped);
        let end = match report.end {
            DrainEnd::Quiet => "ancienne connexion tue",
            DrainEnd::Timeout => "délai maximal",
            DrainEnd::Closed => "ancienne connexion fermée",
        };
        self.notice(format!(
            "rotation {}: pause d'entrée {} ms, drainage {} ms ({end}, {} blocs reçus, dernier \
             message il y a {silent_for} ms), sortie retenue {} ms dont {} ms de silence de tête \
             ignorés, {} ms perdus",
            if report.forced { "forcée " } else { "" },
            report.input_quiet.as_millis(),
            report.drain.as_millis(),
            self.drain_audio,
            ms(held),
            ms(skipped),
            ms(lost),
        ));
    }

    fn on_connection(&mut self, conn: ConnId, event: ConnEvent) {
        match event {
            ConnEvent::Message(msg) => self.on_message(conn, &msg),
            ConnEvent::Closed { reason } => {
                self.writers.remove(&conn);
                let was_live =
                    self.route == Some(conn) || self.reconnector.active_conn() == Some(conn);
                if was_live && !reason.is_empty() && !reason.starts_with("1000") {
                    self.emit(EngineEvent::Error {
                        side: self.side,
                        message: format!("connexion fermée : {reason}"),
                        fatal: false,
                    });
                }
                if self.route == Some(conn) {
                    self.route = None;
                }
                self.handle(Event::Closed { conn });
                self.last_message.remove(&conn);
            }
            ConnEvent::Failed { status, error } => {
                self.writers.remove(&conn);
                self.emit(EngineEvent::Error {
                    side: self.side,
                    message: error,
                    fatal: false,
                });
                self.handle(Event::OpenFailed {
                    conn,
                    http_status: status,
                });
                self.last_message.remove(&conn);
            }
        }
    }

    /// Audio et transcriptions d'une connexion jouée (active ou drainée).
    fn on_content(
        &mut self,
        conn: ConnId,
        msg: &ServerMessage,
        content: &ServerContent,
        draining: bool,
    ) {
        for chunk in msg.audio_chunks() {
            let samples = match pcm::decode_pcm16le_base64(&chunk.data) {
                Ok(samples) => samples,
                Err(e) => {
                    self.emit(EngineEvent::Error {
                        side: self.side,
                        message: format!("audio reçu illisible : {e}"),
                        fatal: false,
                    });
                    continue;
                }
            };
            if draining {
                self.drain_audio += 1;
                let voice = rms_dbfs(&samples) > VOICE_DBFS;
                self.handle(Event::DrainOutput { conn, voice });
                self.play(samples);
            } else if self.draining.is_some() {
                if self.held.len() == HELD_MAX {
                    self.held_dropped += self.held.pop_front().map_or(0, |b| b.len());
                }
                self.held.push_back(samples);
            } else {
                self.play(samples);
            }
        }
        for (kind, transcription) in [
            (TranscriptKind::Source, &content.input_transcription),
            (TranscriptKind::Translation, &content.output_transcription),
        ] {
            if let Some(t) = transcription.as_ref().filter(|t| !t.text.is_empty()) {
                self.emit(EngineEvent::Transcript {
                    side: self.side,
                    kind,
                    text: t.text.clone(),
                    lang: t.language_code.as_deref().map(Lang::new),
                });
            }
        }
    }

    fn on_message(&mut self, conn: ConnId, msg: &ServerMessage) {
        self.last_message.insert(conn, Instant::now());
        if msg.setup_complete.is_some() {
            self.handle(Event::SetupComplete { conn });
        }
        if let Some(update) = &msg.session_resumption_update
            && update.resumable
            && let Some(handle) = &update.new_handle
        {
            self.handle(Event::ResumptionHandle {
                conn,
                handle: handle.clone(),
            });
        }
        if let Some(go_away) = &msg.go_away {
            if self.reconnector.active_conn() == Some(conn) {
                self.notice(format!(
                    "goAway du serveur (temps restant {})",
                    go_away.time_left.as_deref().unwrap_or("?")
                ));
            }
            self.handle(Event::GoAway { conn });
        }
        if let Some(content) = &msg.server_content {
            self.handle(Event::ServerContent { conn });
            // Sortie jouée : celle de l'ancienne connexion pendant un drainage,
            // sinon celle de la connexion active ; les autres (en attente) sont
            // ignorées, sauf leur usage (facturé), compté plus bas.
            let draining = self.draining == Some(conn);
            if draining || self.route == Some(conn) {
                self.on_content(conn, msg, content, draining);
            }
        }
        if let Some(usage) = &msg.usage_metadata {
            self.emit(EngineEvent::Usage {
                side: self.side,
                prompt_tokens: usage.prompt_token_count.unwrap_or(0),
                response_tokens: usage.response_token_count.unwrap_or(0),
            });
        }
    }
}

async fn drive(
    engine: GeminiEngine,
    io: EngineIo,
    events: Sender<EngineEvent>,
    mut stop: watch::Receiver<bool>,
) {
    let (conn_tx, mut conn_rx) = mpsc::channel(256);
    let side = io.side;
    let reconnect = engine.reconnect;
    let mut driver = Driver {
        engine,
        side,
        io,
        events,
        reconnector: Reconnector::new(reconnect),
        writers: HashMap::new(),
        route: None,
        backlog: VecDeque::new(),
        pending: Vec::new(),
        conn_tx,
        tap: LatencyTap::new(side, INPUT_RATE, OUTPUT_RATE),
        dropped_chunks: 0,
        connected_once: false,
        draining: None,
        held: VecDeque::new(),
        drain_audio: 0,
        last_message: HashMap::new(),
        held_dropped: 0,
        silence_msg: protocol::audio_message(&[0.0; CHUNK]),
        gap: InputGapFiller::new(INPUT_RATE, INPUT_GRACE, Instant::now()),
        input_seen: false,
        dropped_silence: 0,
        out_queue: VecDeque::new(),
        queued: 0,
        consumer: ConsumerWatch::new(NO_CONSUMER, Instant::now()),
        unheard: 0,
    };
    if let Some(n) = driver
        .engine
        .context_window_compression
        .and_then(|c| c.trigger_tokens)
    {
        driver.notice(format!(
            "compression du contexte dès {n} jetons (réglage de développement)"
        ));
    }
    driver.handle(Event::Start);
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => driver.on_tick(),
            Some((conn, event)) = conn_rx.recv() => driver.on_connection(conn, event),
            _ = stop.changed() => break,
        }
    }
    driver.handle(Event::Stop);
    if driver.dropped_silence > 0 {
        driver.notice(format!(
            "{} ms de silence de sortie sautés pour limiter la latence",
            driver.dropped_silence * 1000 / u64::from(OUTPUT_RATE)
        ));
    }
    if driver.unheard > 0 {
        driver.notice(format!(
            "{} ms de sortie jetés faute d'auditeur",
            driver.unheard * 1000 / u64::from(OUTPUT_RATE)
        ));
    }
    if driver.dropped_chunks > 0 {
        driver.emit(EngineEvent::Error {
            side,
            message: format!(
                "{} blocs audio de 100 ms non envoyés",
                driver.dropped_chunks
            ),
            fatal: false,
        });
    }
    // Laisse aux tâches le temps d'envoyer leur trame de fermeture.
    tokio::time::sleep(Duration::from_millis(200)).await;
}

async fn run_connection(
    conn: ConnId,
    api_key: String,
    params: SetupParams,
    mut outgoing: mpsc::Receiver<Message>,
    events: mpsc::Sender<(ConnId, ConnEvent)>,
    fault: Option<Fault>,
) {
    let ws = match session::connect(&api_key).await {
        Ok(ws) => ws,
        Err(e) => {
            let status = match &e {
                ConnectError::Http { status, .. } => Some(*status),
                _ => None,
            };
            let _ = events
                .send((
                    conn,
                    ConnEvent::Failed {
                        status,
                        error: e.to_string(),
                    },
                ))
                .await;
            return;
        }
    };
    let (mut sink, mut stream) = ws.split();
    if let Err(e) = sink
        .send(Message::text(protocol::setup_message(&params)))
        .await
    {
        let _ = events
            .send((
                conn,
                ConnEvent::Failed {
                    status: None,
                    error: format!("envoi du setup : {e}"),
                },
            ))
            .await;
        return;
    }
    let mut ping = tokio::time::interval(PING_PERIOD);
    ping.tick().await;
    let fault_after = match fault {
        Some(Fault::Stall(d) | Fault::Drop(d)) => d,
        None => Duration::MAX,
    };
    let fault_timer = tokio::time::sleep(fault_after.min(Duration::from_secs(1 << 30)));
    tokio::pin!(fault_timer);
    let mut stalled = false;
    let reason = loop {
        let text = tokio::select! {
            outgoing_msg = outgoing.recv() => match outgoing_msg {
                Some(msg) => {
                    if let Err(e) = sink.send(msg).await {
                        break format!("envoi : {e}");
                    }
                    continue;
                }
                None => {
                    // Fermeture demandée par le pilote.
                    let _ = sink.send(Message::Close(None)).await;
                    break String::new();
                }
            },
            frame = stream.next() => match frame {
                Some(Ok(Message::Text(t))) => t.to_string(),
                Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                Some(Ok(Message::Close(frame))) => {
                    break frame.map_or(String::new(), |f| format!("{} {}", f.code, f.reason));
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => break format!("réception : {e}"),
                None => break "flux terminé".into(),
            },
            _ = ping.tick() => {
                let _ = sink.send(Message::Ping(Default::default())).await;
                continue;
            }
            _ = &mut fault_timer, if fault.is_some() && !stalled => match fault {
                Some(Fault::Drop(_)) => break "panne simulée : coupure".into(),
                _ => {
                    stalled = true;
                    continue;
                }
            },
        };
        if stalled {
            continue;
        }
        if let Ok(msg) = ServerMessage::parse(&text)
            && events
                .send((conn, ConnEvent::Message(Box::new(msg))))
                .await
                .is_err()
        {
            break String::new();
        }
    };
    let _ = events.send((conn, ConnEvent::Closed { reason })).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_spec() {
        assert_eq!(
            Fault::parse("stall:30"),
            Some(Fault::Stall(Duration::from_secs(30)))
        );
        assert_eq!(
            Fault::parse("drop: 5"),
            Some(Fault::Drop(Duration::from_secs(5)))
        );
        assert_eq!(Fault::parse("drop"), None);
        assert_eq!(Fault::parse("freeze:3"), None);
    }
}
