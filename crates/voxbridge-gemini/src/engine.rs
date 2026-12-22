//! Moteur Gemini derrière l'interface commune : un thread avec un runtime
//! tokio pilote les connexions selon [`Reconnector`] (rotation pendant une
//! pause avec drainage de l'ancienne connexion, reprise de session, backoff,
//! watchdog).

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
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
use voxbridge_core::i18n::tr;
use voxbridge_core::latency::LatencyTap;
use voxbridge_core::pcm;
use voxbridge_core::vad::rms_dbfs;
use voxbridge_core::voice::ConsumerWatch;

use crate::protocol::{self, Compression, ServerContent, ServerMessage, SetupParams};
use crate::reconnect::{
    Action, ConnId, DrainEnd, Event, ReconnectConfig, Reconnector, RotationReport,
};
use crate::session::{
    self, ConnectError, is_language_refusal, is_permanent_http, is_refusal_close,
};
use crate::wording;

const INPUT_RATE: u32 = 16_000;
const OUTPUT_RATE: u32 = 24_000;
/// 100 ms à 16 kHz, taille recommandée par la documentation.
const CHUNK: usize = 1_600;
/// Audio gardé pendant une reconnexion : 8 s (dont l'audio renvoyé après un
/// gel, voir `REPLAY_MARGIN`).
const BACKLOG_MAX: usize = 80;
/// Après un gel, l'audio envoyé depuis la dernière réponse (moins cette marge,
/// la parole entendue mais pas encore traduite) est renvoyé à la nouvelle
/// connexion : quelques mots peuvent être traduits deux fois, aucun perdu.
const REPLAY_MARGIN: Duration = Duration::from_secs(1);
/// Écart entre deux réponses du serveur signalé (normal : 250 ms, 758 ms au
/// plus mesurés), pour régler le watchdog.
const SERVER_GAP_NOTICE: Duration = Duration::from_millis(1_500);
/// Relevé (pongs, état TCP) dès ce délai sans réponse, avant le watchdog :
/// diagnostique aussi les pauses du serveur qui se résolvent seules.
const SERVER_SILENCE_PROBE: Duration = Duration::from_secs(2);
/// Messages en attente d'envoi par connexion avant de jeter.
const WRITER_QUEUE: usize = 64;
const PING_PERIOD: Duration = Duration::from_secs(15);
/// Délai laissé à une connexion pour se fermer avant d'abandonner sa tâche.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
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
/// Attente maximale dans `out_queue` ; au-delà, le plus ancien est jeté.
/// Au-dessus de la sortie retenue d'un drainage, qui y passe d'un coup.
const QUEUE_MAX_MS: usize = 20_000;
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
    /// Après ce délai, la tâche de la connexion ne fait plus rien, pas même
    /// fermer quand on le lui demande (envoi bloqué sur un TCP figé).
    Freeze(Duration),
}

impl Fault {
    /// `stall:30`, `drop:30` ou `freeze:30` (secondes).
    pub fn parse(spec: &str) -> Option<Self> {
        let (kind, secs) = spec.split_once(':')?;
        let after = Duration::from_secs(secs.trim().parse().ok()?);
        match kind.trim() {
            "stall" => Some(Fault::Stall(after)),
            "drop" => Some(Fault::Drop(after)),
            "freeze" => Some(Fault::Freeze(after)),
            _ => None,
        }
    }
}

/// Relevés d'une connexion, tenus par sa tâche et lus par le pilote quand elle
/// ne répond plus : distinguer un serveur figé (le transport vit : pongs,
/// accusés TCP), un chemin réseau coupé, ou des messages qu'on ne sait pas lire.
#[derive(Debug, Default)]
struct ConnDiag {
    local_port: Option<u16>,
    last_frame: Option<Instant>,
    last_pong: Option<Instant>,
    pings: u32,
    pongs: u32,
    unreadable: u32,
    last_unreadable: Option<String>,
}

type SharedDiag = Arc<Mutex<ConnDiag>>;

fn lock_diag(diag: &SharedDiag) -> std::sync::MutexGuard<'_, ConnDiag> {
    diag.lock().unwrap_or_else(|e| e.into_inner())
}

fn age_ms(t: Option<Instant>) -> String {
    t.map_or("jamais".to_owned(), |t| {
        format!("{} ms", t.elapsed().as_millis())
    })
}

/// État TCP de la socket (port local) vu par le noyau (`ss -tin`) : files,
/// RTT, retransmissions, âge du dernier envoi, de la dernière réception et du
/// dernier accusé de réception.
fn tcp_summary(port: u16) -> String {
    let filter = format!("sport = :{port}");
    let out = match std::process::Command::new("ss")
        .args(["-tinH", "state", "all", &filter])
        .output()
    {
        Ok(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
        Err(e) => return format!("ss indisponible ({e})"),
    };
    let mut lines = out.lines();
    let Some(first) = lines.next() else {
        return "socket déjà fermée".into();
    };
    let queues: Vec<&str> = first
        .split_whitespace()
        .filter(|t| t.parse::<u64>().is_ok())
        .take(2)
        .collect();
    const KEYS: [&str; 9] = [
        "rtt:",
        "retrans:",
        "unacked:",
        "lost:",
        "lastsnd:",
        "lastrcv:",
        "lastack:",
        "notsent:",
        "bytes_received:",
    ];
    let info: Vec<&str> = lines
        .flat_map(str::split_whitespace)
        .filter(|t| KEYS.iter().any(|k| t.starts_with(k)))
        .collect();
    format!(
        "{} {} {}",
        first.split_whitespace().next().unwrap_or("?"),
        queues.first().map_or(String::new(), |r| format!(
            "recv-q {r} send-q {}",
            queues.get(1).unwrap_or(&"?")
        )),
        info.join(" ")
    )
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
    /// L'audio reçu avant la première connexion lui est envoyé (sous-titres :
    /// texte en retard plutôt que perdu quand le setup tarde, ≈ 1 fois sur 5
    /// le 2026-10-20) ; sinon il est jeté (traduction jouée : périmée).
    pub keep_early_audio: bool,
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
    /// Tâche de chaque connexion, jusqu'à sa fin ou sa fermeture demandée.
    tasks: HashMap<ConnId, tokio::task::AbortHandle>,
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
    diags: HashMap<ConnId, SharedDiag>,
    /// Audio envoyé récemment à la connexion active, renvoyé après un gel.
    sent: VecDeque<(Instant, String)>,
    /// Dernière réponse (`serverContent`) de la connexion jouée.
    last_content: Option<(ConnId, Instant)>,
    longest_server_gap: Duration,
    /// Relevé déjà fait pour le silence en cours.
    silence_probed: bool,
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
    /// Échantillons de sortie jetés parce que la file dépassait `QUEUE_MAX_MS`.
    late_dropped: u64,
    /// Cause du dernier refus définitif d'une connexion.
    refusal: Option<String>,
}

/// Jette le début de `queue` tant qu'elle dépasse `max` échantillons ;
/// renvoie le nombre d'échantillons jetés.
fn trim_queue(queue: &mut VecDeque<Vec<f32>>, queued: &mut usize, max: usize) -> usize {
    let mut dropped = 0;
    while *queued > max {
        let Some(block) = queue.pop_front() else {
            break;
        };
        *queued -= block.len();
        dropped += block.len();
    }
    dropped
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
                    let diag = SharedDiag::default();
                    self.diags.insert(conn, diag.clone());
                    let params = SetupParams {
                        model: self.engine.model.clone(),
                        target_language_code: self.engine.target_language.clone(),
                        echo_target_language: self.engine.echo_target_language,
                        session_resumption: true,
                        resume_handle,
                        context_window_compression: self.engine.context_window_compression,
                    };
                    let task = tokio::spawn(run_connection(
                        conn,
                        self.engine.api_key.clone(),
                        params,
                        rx,
                        self.conn_tx.clone(),
                        self.engine.fault.filter(|_| conn == 0),
                        diag,
                    ));
                    self.tasks.insert(conn, task.abort_handle());
                }
                Action::Close { conn } => {
                    // Fermer le canal demande à la tâche de fermer le WebSocket.
                    self.writers.remove(&conn);
                    if self.route == Some(conn) {
                        self.route = None;
                    }
                    // Une tâche figée (envoi bloqué sur un TCP gelé) ne verrait
                    // jamais la demande : abandonnée, avec sa socket, après un délai.
                    if let Some(task) = self.tasks.remove(&conn) {
                        let (events, side) = (self.events.clone(), self.side);
                        tokio::spawn(async move {
                            tokio::time::sleep(CLOSE_GRACE).await;
                            if !task.is_finished() {
                                task.abort();
                                let _ = events.send(EngineEvent::Diagnostic {
                                    side,
                                    message: format!("connexion {conn} figée abandonnée"),
                                });
                            }
                        });
                    }
                }
                Action::Stalled { conn, since } => self.on_stalled(conn, since),
                Action::Drain { conn } => {
                    self.draining = Some(conn);
                    self.drain_audio = 0;
                }
                Action::EndDrain { conn, report } => self.end_drain(conn, report),
                Action::RouteAudio { conn } => {
                    self.route = Some(conn);
                    if !self.connected_once {
                        // Audio accumulé avant la première connexion : périmé
                        // pour une traduction jouée.
                        self.connected_once = true;
                        if !self.engine.keep_early_audio {
                            self.backlog.clear();
                        }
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
                Action::Fatal => {
                    let cause = self.refusal.take().unwrap_or_default();
                    self.emit(EngineEvent::Error {
                        side: self.side,
                        message: tr!(
                            format!("connexion refusée par Gemini : {cause}"),
                            format!("connection refused by Gemini: {cause}"),
                            format!("Gemini 拒绝连接：{cause}"),
                        ),
                        fatal: true,
                    });
                }
            }
        }
    }

    fn send_audio(&mut self, msg: String) {
        match self.route.and_then(|c| self.writers.get(&c)) {
            Some(tx) => {
                if tx.try_send(Message::text(msg.clone())).is_err() {
                    self.dropped_chunks += 1;
                }
                if self.sent.len() == BACKLOG_MAX {
                    self.sent.pop_front();
                }
                self.sent.push_back((Instant::now(), msg));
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
                self.notice(wording::input_back());
            }
            self.gap.on_input(now);
            self.input_seen = true;
        }
        let was_filling = self.gap.is_filling();
        let due = self.gap.due(now);
        if due > 0 {
            // Avant le premier audio (branchement en cours), rien d'anormal.
            if !was_filling && self.input_seen {
                self.notice(
                    tr!(
                        "entrée muette : du silence est envoyé à sa place",
                        "input silent: silence is sent in its place",
                        "输入无声：改为发送静音",
                    )
                    .into(),
                );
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
        self.probe_server_silence();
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

    /// Détail de mise au point : journal seulement (voir
    /// [`EngineEvent::Diagnostic`]).
    fn diagnostic(&self, message: String) {
        self.emit(EngineEvent::Diagnostic {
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
                    Side::Outgoing => tr!(
                        "aucune appli n'utilise le micro traduit ?",
                        "no app is using the translated mic?",
                        "没有应用在使用翻译麦克风？",
                    ),
                    Side::Incoming => tr!(
                        "sortie audio indisponible ?",
                        "audio output unavailable?",
                        "音频输出不可用？",
                    ),
                };
                self.notice(tr!(
                    format!("sortie non lue ({hint}) : la traduction n'est pas mise en attente"),
                    format!("output not played ({hint}): the translation isn't queued"),
                    format!("输出未被播放（{hint}）：译文不会排队等待"),
                ));
            }
            Some(false) => self.notice(
                tr!(
                    "sortie de nouveau lue",
                    "output played again",
                    "输出已恢复播放",
                )
                .into(),
            ),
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
        let queue_max = OUTPUT_RATE as usize * QUEUE_MAX_MS / 1000;
        self.late_dropped += trim_queue(&mut self.out_queue, &mut self.queued, queue_max) as u64;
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
        self.diagnostic(format!(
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

    /// La connexion active ne répond plus : diagnostic, puis l'audio envoyé
    /// depuis sa dernière réponse (moins `REPLAY_MARGIN`) est gardé pour la
    /// suivante (la fermeture et la reconnexion suivent).
    fn on_stalled(&mut self, conn: ConnId, since: Instant) {
        let diag = self
            .diags
            .get(&conn)
            .map(|d| std::mem::take(&mut *lock_diag(d)))
            .unwrap_or_default();
        let tcp = diag
            .local_port
            .map_or("port local inconnu".to_owned(), tcp_summary);
        let unreadable = diag
            .last_unreadable
            .map_or(String::new(), |m| format!(", dernier : {m}"));
        let from = since.checked_sub(REPLAY_MARGIN).unwrap_or(since);
        self.backlog.clear();
        self.backlog.extend(
            self.sent
                .iter()
                .filter(|(t, _)| *t >= from)
                .map(|(_, m)| m.clone()),
        );
        self.sent.clear();
        self.diagnostic(format!(
            "connexion figée : aucune réponse depuis {} ms ; dernier message il y a {}, \
             dernière trame {}, dernier pong {} ({}/{} pings), {} message(s) illisible(s){unreadable} ; \
             TCP : {tcp} ; {} ms d'audio renvoyés à la connexion suivante",
            since.elapsed().as_millis(),
            age_ms(self.last_message.get(&conn).copied()),
            age_ms(diag.last_frame),
            age_ms(diag.last_pong),
            diag.pongs,
            diag.pings,
            diag.unreadable,
            self.backlog.len() * 100,
        ));
    }

    /// Écart entre deux réponses de la connexion jouée (réglage du watchdog).
    fn on_server_content_gap(&mut self, conn: ConnId) {
        let now = Instant::now();
        if let Some((c, t)) = self.last_content
            && c == conn
        {
            let gap = now.duration_since(t);
            self.longest_server_gap = self.longest_server_gap.max(gap);
            if gap >= SERVER_GAP_NOTICE {
                self.notice(format!("serveur muet {} ms puis reprise", gap.as_millis()));
            }
        }
        self.last_content = Some((conn, now));
        self.silence_probed = false;
    }

    fn probe_server_silence(&mut self) {
        let Some((conn, t)) = self.last_content else {
            return;
        };
        if self.route != Some(conn) || self.silence_probed || t.elapsed() < SERVER_SILENCE_PROBE {
            return;
        }
        self.silence_probed = true;
        let Some((last_frame, last_pong, pongs, pings, port)) = self.diags.get(&conn).map(|d| {
            let d = lock_diag(d);
            (d.last_frame, d.last_pong, d.pongs, d.pings, d.local_port)
        }) else {
            return;
        };
        self.notice(format!(
            "serveur muet depuis {} ms : dernière trame {}, dernier pong {} ({pongs}/{pings} pings) ; \
             TCP : {}",
            t.elapsed().as_millis(),
            age_ms(last_frame),
            age_ms(last_pong),
            port.map_or("port local inconnu".to_owned(), tcp_summary),
        ));
    }

    fn on_connection(&mut self, conn: ConnId, event: ConnEvent) {
        match event {
            ConnEvent::Message(msg) => self.on_message(conn, &msg),
            ConnEvent::Closed { reason } => {
                self.writers.remove(&conn);
                self.tasks.remove(&conn);
                let was_live =
                    self.route == Some(conn) || self.reconnector.active_conn() == Some(conn);
                let opening = self.reconnector.opening_conn() == Some(conn);
                if (was_live || opening) && !reason.is_empty() && !reason.starts_with("1000") {
                    self.emit(EngineEvent::Error {
                        side: self.side,
                        message: tr!(
                            format!("connexion fermée : {reason}"),
                            format!("connection closed: {reason}"),
                            format!("连接已关闭：{reason}"),
                        ),
                        fatal: false,
                    });
                }
                if self.route == Some(conn) {
                    self.route = None;
                }
                if is_language_refusal(&reason) {
                    let lang = &self.engine.target_language;
                    self.refusal = Some(tr!(
                        format!("langue « {lang} » non prise en charge"),
                        format!("language “{lang}” not supported"),
                        format!("不支持语言“{lang}”"),
                    ));
                    self.handle(Event::Refused { conn });
                } else if opening && is_refusal_close(&reason) {
                    self.refusal = Some(reason);
                    self.handle(Event::Refused { conn });
                } else {
                    self.handle(Event::Closed { conn });
                }
                self.last_message.remove(&conn);
                self.diags.remove(&conn);
            }
            ConnEvent::Failed { status, error } => {
                self.writers.remove(&conn);
                self.tasks.remove(&conn);
                // Une connexion déjà abandonnée (setup trop long) qui échoue
                // plus tard n'est plus un incident.
                if self.reconnector.opening_conn() == Some(conn) {
                    self.emit(EngineEvent::Error {
                        side: self.side,
                        message: error.clone(),
                        fatal: false,
                    });
                    if status.is_some_and(is_permanent_http) {
                        self.refusal = Some(error);
                        self.handle(Event::Refused { conn });
                    } else {
                        self.handle(Event::OpenFailed {
                            conn,
                            http_status: status,
                        });
                    }
                }
                self.last_message.remove(&conn);
                self.diags.remove(&conn);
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
                        message: tr!(
                            format!("audio reçu illisible : {e}"),
                            format!("unreadable audio received: {e}"),
                            format!("收到的音频无法读取：{e}"),
                        ),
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
                self.diagnostic(format!(
                    "goAway du serveur (temps restant {})",
                    go_away.time_left.as_deref().unwrap_or("?")
                ));
            }
            self.handle(Event::GoAway { conn });
        }
        if let Some(content) = &msg.server_content {
            if self.route == Some(conn) {
                self.on_server_content_gap(conn);
            }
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
        tasks: HashMap::new(),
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
        diags: HashMap::new(),
        sent: VecDeque::new(),
        last_content: None,
        longest_server_gap: Duration::ZERO,
        silence_probed: false,
        held_dropped: 0,
        silence_msg: protocol::audio_message(&[0.0; CHUNK]),
        gap: InputGapFiller::new(INPUT_RATE, INPUT_GRACE, Instant::now()),
        input_seen: false,
        dropped_silence: 0,
        out_queue: VecDeque::new(),
        queued: 0,
        consumer: ConsumerWatch::new(NO_CONSUMER, Instant::now()),
        unheard: 0,
        late_dropped: 0,
        refusal: None,
    };
    if let Some(n) = driver
        .engine
        .context_window_compression
        .and_then(|c| c.trigger_tokens)
    {
        driver.diagnostic(format!(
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
        driver.diagnostic(format!(
            "{} ms de silence de sortie sautés pour limiter la latence",
            driver.dropped_silence * 1000 / u64::from(OUTPUT_RATE)
        ));
    }
    driver.diagnostic(format!(
        "plus long silence du serveur hors gels : {} ms",
        driver.longest_server_gap.as_millis()
    ));
    if driver.late_dropped > 0 {
        driver.diagnostic(format!(
            "{} ms de traduction jetés : plus de {} s en attente",
            driver.late_dropped * 1000 / u64::from(OUTPUT_RATE),
            QUEUE_MAX_MS / 1000
        ));
    }
    if driver.unheard > 0 {
        driver.diagnostic(format!(
            "{} ms de sortie jetés faute d'auditeur",
            driver.unheard * 1000 / u64::from(OUTPUT_RATE)
        ));
    }
    if driver.dropped_chunks > 0 {
        driver.emit(EngineEvent::Error {
            side,
            message: {
                let n = driver.dropped_chunks;
                tr!(
                    format!("{n} blocs audio de 100 ms non envoyés"),
                    format!("{n} audio blocks of 100 ms not sent"),
                    format!("{n} 个 100 毫秒的音频块未发送"),
                )
            },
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
    diag: SharedDiag,
) {
    let ws = match session::connect(&api_key).await {
        Ok(ws) => {
            lock_diag(&diag).local_port =
                ws.get_ref().get_ref().local_addr().ok().map(|a| a.port());
            ws
        }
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
                    error: wording::sending_setup(&e),
                },
            ))
            .await;
        return;
    }
    let mut ping = tokio::time::interval(PING_PERIOD);
    ping.tick().await;
    let fault_after = match fault {
        Some(Fault::Stall(d) | Fault::Drop(d) | Fault::Freeze(d)) => d,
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
                        break tr!(
                            format!("envoi : {e}"),
                            format!("sending: {e}"),
                            format!("发送：{e}"),
                        );
                    }
                    continue;
                }
                None => {
                    // Fermeture demandée par le pilote.
                    let _ = sink.send(Message::Close(None)).await;
                    break String::new();
                }
            },
            frame = stream.next() => {
                if let Some(Ok(f)) = &frame {
                    let mut d = lock_diag(&diag);
                    d.last_frame = Some(Instant::now());
                    if matches!(f, Message::Pong(_)) {
                        d.last_pong = d.last_frame;
                        d.pongs += 1;
                    }
                }
                match frame {
                Some(Ok(Message::Text(t))) => t.to_string(),
                Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                Some(Ok(Message::Close(frame))) => {
                    break frame.map_or(String::new(), |f| format!("{} {}", f.code, f.reason));
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => break tr!(
                    format!("réception : {e}"),
                    format!("receiving: {e}"),
                    format!("接收：{e}"),
                ),
                None => break tr!("flux terminé", "stream ended", "数据流已结束").into(),
                }
            },
            _ = ping.tick() => {
                lock_diag(&diag).pings += 1;
                let _ = sink.send(Message::Ping(Default::default())).await;
                continue;
            }
            _ = &mut fault_timer, if fault.is_some() && !stalled => match fault {
                Some(Fault::Drop(_)) => break "panne simulée : coupure".into(),
                Some(Fault::Freeze(_)) => std::future::pending().await,
                _ => {
                    stalled = true;
                    continue;
                }
            },
        };
        if stalled {
            continue;
        }
        match ServerMessage::parse(&text) {
            Ok(msg) => {
                if events
                    .send((conn, ConnEvent::Message(Box::new(msg))))
                    .await
                    .is_err()
                {
                    break String::new();
                }
            }
            Err(e) => {
                // Gardé pour le diagnostic (tronqué, clé masquée) au lieu d'être ignoré.
                let mut d = lock_diag(&diag);
                d.unreadable += 1;
                let head: String = text.chars().take(200).collect();
                d.last_unreadable = Some(format!("{e} : {}", session::redact(&head, &api_key)));
            }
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
        assert_eq!(
            Fault::parse("freeze:3"),
            Some(Fault::Freeze(Duration::from_secs(3)))
        );
        assert_eq!(Fault::parse("gel:3"), None);
    }

    #[test]
    fn queue_is_trimmed_from_the_oldest_block() {
        let mut queue: VecDeque<Vec<f32>> = (0..5).map(|i| vec![i as f32; 10]).collect();
        let mut queued = 50;
        assert_eq!(trim_queue(&mut queue, &mut queued, 50), 0);
        assert_eq!(trim_queue(&mut queue, &mut queued, 25), 30);
        assert_eq!(queued, 20);
        assert_eq!(queue.front().unwrap()[0], 3.0);
    }

    /// Contre le vrai serveur : un code de langue inconnu arrête la session
    /// au lieu de la reconnecter sans fin.
    /// `GEMINI_API_KEY=… cargo test -p voxbridge-gemini --lib -- --ignored unknown_language`
    #[test]
    #[ignore = "accès réseau à Google, clé réelle"]
    fn unknown_language_stops_the_session() {
        session::install_crypto_provider();
        let engine = Box::new(GeminiEngine {
            api_key: std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY absente"),
            model: "gemini-3.5-live-translate-preview".into(),
            target_language: "xx".into(),
            echo_target_language: false,
            context_window_compression: None,
            reconnect: ReconnectConfig::default(),
            fault: None,
            keep_early_audio: true,
        });
        let (mut input, engine_input) = rtrb::RingBuffer::new(64_000);
        let (engine_output, _output) = rtrb::RingBuffer::new(48_000);
        let (tx, events) = std::sync::mpsc::channel();
        let io = EngineIo {
            side: Side::Incoming,
            input: engine_input,
            output: voxbridge_core::voice::OutputSink::new(engine_output, OUTPUT_RATE),
        };
        for _ in 0..32_000 {
            let _ = input.push(0.0);
        }
        let session = engine.start(io, tx).unwrap();
        std::thread::sleep(Duration::from_secs(12));
        session.stop();
        let events: Vec<EngineEvent> = events.try_iter().collect();
        let fatal = events.iter().filter(|e| {
            matches!(e, EngineEvent::Error { message, fatal: true, .. } if message.contains("« xx »"))
        });
        assert_eq!(fatal.count(), 1, "{events:?}");
        let reconnected = events.iter().any(|e| {
            matches!(
                e,
                EngineEvent::Status {
                    status: voxbridge_core::engine::EngineStatus::Reconnecting { .. },
                    ..
                }
            )
        });
        assert!(!reconnected, "{events:?}");
    }
}
