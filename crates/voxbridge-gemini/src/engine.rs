//! Moteur Gemini derrière l'interface commune : un thread avec un runtime
//! tokio pilote les connexions selon [`Reconnector`] (rotation sur `goAway`
//! avec reprise de session, backoff, watchdog).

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
use voxbridge_core::latency::LatencyTap;
use voxbridge_core::pcm;

use crate::protocol::{self, ServerMessage, SetupParams};
use crate::reconnect::{Action, ConnId, Event, ReconnectConfig, Reconnector};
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

pub struct GeminiEngine {
    pub api_key: String,
    pub model: String,
    pub target_language: String,
    pub echo_target_language: bool,
    pub reconnect: ReconnectConfig,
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
                    };
                    tokio::spawn(run_connection(
                        conn,
                        self.engine.api_key.clone(),
                        params,
                        rx,
                        self.conn_tx.clone(),
                    ));
                }
                Action::Close { conn } => {
                    // Fermer le canal demande à la tâche de fermer le WebSocket.
                    self.writers.remove(&conn);
                    if self.route == Some(conn) {
                        self.route = None;
                    }
                }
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
        let available = self.io.input.slots();
        if available > 0
            && let Ok(chunk) = self.io.input.read_chunk(available)
        {
            let (a, b) = chunk.as_slices();
            self.pending.extend_from_slice(a);
            self.pending.extend_from_slice(b);
            chunk.commit_all();
        }
        let now = Instant::now();
        while self.pending.len() >= CHUNK {
            let block: Vec<f32> = self.pending.drain(..CHUNK).collect();
            let speech = self.tap.input(&block, now);
            self.handle(Event::AudioSent { speech });
            self.send_audio(protocol::audio_message(&block));
        }
        self.handle(Event::Tick);
        if let Some(event) = self.tap.levels(now) {
            self.emit(event);
        }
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
            }
        }
    }

    fn on_message(&mut self, conn: ConnId, msg: &ServerMessage) {
        if msg.setup_complete.is_some() {
            self.handle(Event::SetupComplete { conn });
        }
        if let Some(update) = &msg.session_resumption_update
            && update.resumable
            && let Some(handle) = &update.new_handle
        {
            self.handle(Event::ResumptionHandle {
                handle: handle.clone(),
            });
        }
        if msg.go_away.is_some() {
            self.handle(Event::GoAway { conn });
        }
        if let Some(content) = &msg.server_content {
            self.handle(Event::ServerContent { conn });
            // Seule la connexion qui reçoit l'audio produit la traduction jouée.
            if self.route == Some(conn) {
                for chunk in msg.audio_chunks() {
                    match pcm::decode_pcm16le_base64(&chunk.data) {
                        Ok(mut samples) => {
                            if let Some(event) = self.tap.output(&samples, Instant::now()) {
                                self.emit(event);
                            }
                            self.io.output.write(&mut samples);
                        }
                        Err(e) => self.emit(EngineEvent::Error {
                            side: self.side,
                            message: format!("audio reçu illisible : {e}"),
                            fatal: false,
                        }),
                    }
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
    };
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
        };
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
