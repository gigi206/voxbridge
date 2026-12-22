//! Transcription en direct par Gemini (modèle choisi par l'utilisateur,
//! `gemini-3.5-transcribe-live` par défaut) : sous-titres (détection de la
//! parole par le serveur) ou dictée (maintenir pour parler : `activityStart`
//! à l'appui, `activityEnd` au relâchement).
//!
//! Vérifié au spike S-h (2026-10-16) : partiels toutes les ~0,5 s, révisés ;
//! par énoncé, texte final puis `generationComplete` (jamais `turnComplete`)
//! puis `voiceActivity` ACTIVITY_END ; une session sans audio est fermée par
//! le serveur 60 s après son dernier message (1008) ; aucun jeton de reprise ;
//! 10 min par session ; l'audio gardé pendant l'ouverture peut partir d'un
//! coup. Les décalages de `voiceActivity` repartent de zéro à chaque session.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::sync::mpsc as tmpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use voxbridge_core::i18n::tr;
use voxbridge_core::stt::{STT_RATE, SttEvent, dictation_text};

use crate::protocol::WS_ENDPOINT;
use crate::protocol::{self, ServerMessage};
use crate::session::{self, ConnectError, WsStream, is_permanent_http, is_refusal_close, redact};
use crate::wording;

/// Bloc envoyé : 100 ms.
const BLOCK: usize = STT_RATE as usize / 10;
/// Dictée : attente du texte après le relâchement (mesuré : 0,42-0,74 s).
const FINAL_TIMEOUT: Duration = Duration::from_secs(3);
/// Dictée : connexion gardée entre deux appuis (le serveur ferme à 60 s).
const IDLE_CLOSE: Duration = Duration::from_secs(50);
/// Sous-titres : nouvelle session à la première fin d'énoncé passé ce délai,
/// d'office passé le second (limite de 10 min par session). 1 min 40 entre
/// les deux : un énoncé de 40 s finit avant (vérifié sur 10 min de lecture).
const ROTATE_AFTER: Duration = Duration::from_secs(8 * 60);
const ROTATE_FORCE: Duration = Duration::from_secs(9 * 60 + 40);
/// Audio gardé pour renvoyer l'énoncé en cours à une nouvelle session
/// (rotation forcée, coupure) : 30 s en perdait le début (énoncé de 40 s).
const KEEP_SECONDS: usize = 90;
/// Ouverture entière : connexion (TLS, montée en WebSocket) et `setupComplete`,
/// 0,25 à 0,56 s d'habitude (mesuré pour la traduction, même délai qu'elle).
/// Le 2026-10-20, connexions TLS restées sans réponse 14 à 82 s (alors sans
/// limite) : voie muette, sans erreur ; un nouvel essai aboutit en général.
const OPEN_TIMEOUT: Duration = Duration::from_secs(4);
/// Dictée : appui sans son audible (crête sous −50 dBFS) : texte vide tout
/// de suite (Gemini ne répond rien à du silence, vérifié).
const SILENT_PEAK: f32 = 0.003;
/// Reconnexion après une coupure (sous-titres) : 1 s, puis doublé jusqu'à 30 s.
const RETRY_MAX: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscribeConfig {
    /// Modèle, sans le préfixe `models/`.
    pub model: String,
    /// Codes BCP-47 (« fr-FR ») ; vide : détection automatique de la langue.
    pub languages: Vec<String>,
    /// Mode SMART (mise en forme, hésitations retirées) ; sinon VERBATIM.
    pub smart: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Flux continu, énoncés détectés par le serveur.
    Subtitles,
    /// Maintenir pour parler : [`GeminiStt::begin`] / [`GeminiStt::end`].
    Dictation,
}

/// Premier message de la session.
pub fn setup_message(config: &TranscribeConfig, mode: Mode) -> String {
    let mut setup = json!({
        "model": format!("models/{}", config.model),
        "generationConfig": {"responseModalities": ["TEXT"]},
        "inputAudioTranscription": {
            "languageCodes": config.languages,
            "mode": if config.smart { "SMART" } else { "VERBATIM" },
        },
    });
    if mode == Mode::Dictation {
        setup["realtimeInputConfig"] = json!({"automaticActivityDetection": {"disabled": true}});
    }
    json!({ "setup": setup }).to_string()
}

/// `activityStart` (appui) ou `activityEnd` (relâchement).
pub fn activity_message(start: bool) -> String {
    let key = if start {
        "activityStart"
    } else {
        "activityEnd"
    };
    json!({ "realtimeInput": { key: {} } }).to_string()
}

enum Cmd {
    Audio(Vec<f32>),
    Begin,
    End,
    Stop,
}

/// Session de transcription dans son propre thread (runtime tokio).
pub struct GeminiStt {
    tx: tmpsc::UnboundedSender<Cmd>,
}

impl GeminiStt {
    /// Démarre le moteur ; les événements arrivent sur `events`, suivis d'un
    /// appel à `notify`. En sous-titres, la connexion s'ouvre tout de suite ;
    /// en dictée, au premier appui.
    pub fn spawn(
        api_key: String,
        config: TranscribeConfig,
        mode: Mode,
        events: mpsc::Sender<SttEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = tmpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("gemini-stt".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        let _ = events.send(SttEvent::Failed(e.to_string()));
                        notify();
                        return;
                    }
                };
                let worker = Worker::new(api_key, config, mode, events, notify);
                runtime.block_on(worker.run(rx));
            })?;
        Ok(Self { tx })
    }

    /// Audio mono 16 kHz (blocs de toute taille).
    pub fn audio(&self, samples: &[f32]) {
        let _ = self.tx.send(Cmd::Audio(samples.to_vec()));
    }

    /// Dictée : appui (début de l'énoncé).
    pub fn begin(&self) {
        let _ = self.tx.send(Cmd::Begin);
    }

    /// Dictée : relâchement ; le texte arrive en [`SttEvent::Final`], ou
    /// [`SttEvent::Failed`] s'il ne vient pas dans les 3 s.
    pub fn end(&self) {
        let _ = self.tx.send(Cmd::End);
    }

    /// Arrêt : la session est fermée, le thread se termine seul.
    pub fn stop(self) {}
}

impl Drop for GeminiStt {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
    }
}

type Connecting = Pin<Box<dyn Future<Output = Result<WsStream, OpenError>>>>;

/// Échec d'ouverture d'une connexion. `permanent` : refus définitif de
/// Google (clé invalide, setup refusé, HTTP 4xx hors délai, conflit et
/// limite de débit) ; réessayer ne servirait à rien.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OpenError {
    pub(crate) message: String,
    pub(crate) permanent: bool,
}

impl OpenError {
    fn passing(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: false,
        }
    }
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Connexion et setup ; `Ok` au `setupComplete`, échec passé [`OPEN_TIMEOUT`].
pub(crate) async fn open(api_key: String, setup: String) -> Result<WsStream, OpenError> {
    open_to(WS_ENDPOINT, api_key, setup, OPEN_TIMEOUT).await
}

async fn open_to(
    url: &str,
    api_key: String,
    setup: String,
    limit: Duration,
) -> Result<WsStream, OpenError> {
    let deadline = Instant::now() + limit;
    let silent = |connecting: bool| OpenError::passing(wording::no_answer_when(connecting, limit));
    let mut ws = tokio::time::timeout_at(deadline, session::connect_to(url, &api_key))
        .await
        .map_err(|_| silent(true))?
        .map_err(|e| OpenError {
            permanent: matches!(e, ConnectError::Http { status, .. } if is_permanent_http(status)),
            message: e.to_string(),
        })?;
    let answer = tokio::time::timeout_at(deadline, async {
        ws.send(Message::text(setup)).await.map_err(|e| {
            OpenError::passing(wording::sending_setup(&redact(&e.to_string(), &api_key)))
        })?;
        while let Some(message) = ws.next().await {
            match message {
                // Le serveur envoie ses messages en trames binaires (JSON).
                Ok(m @ (Message::Text(_) | Message::Binary(_))) => {
                    let text = message_text(&m);
                    if ServerMessage::parse(&text).is_ok_and(|m| m.setup_complete.is_some()) {
                        return Ok(());
                    }
                }
                Ok(Message::Close(frame)) => {
                    return Err(frame.map_or_else(
                        || OpenError::passing(wording::connection_closed()),
                        |f| OpenError {
                            permanent: is_refusal_close(&format!("{} {}", f.code, f.reason)),
                            message: tr!(
                                format!("refus {} : {}", f.code, f.reason),
                                format!("refusal {}: {}", f.code, f.reason),
                                format!("拒绝 {}：{}", f.code, f.reason),
                            ),
                        },
                    ));
                }
                Ok(_) => {}
                Err(e) => return Err(OpenError::passing(redact(&e.to_string(), &api_key))),
            }
        }
        Err(OpenError::passing(tr!(
            "connexion fermée avant le setup",
            "connection closed before the setup",
            "连接在设置前关闭",
        )))
    })
    .await;
    match answer {
        Ok(Ok(())) => Ok(ws),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(silent(false)),
    }
}

/// Ce qu'un message du serveur apporte à la transcription.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Incoming {
    Interim(String),
    Final(String),
    Start(Option<f64>),
    End(Option<f64>),
    Complete,
}

pub(crate) fn incoming(message: &ServerMessage) -> Vec<Incoming> {
    let mut out = Vec::new();
    if let Some(content) = &message.server_content {
        if let Some(t) = &content.interim_input_transcription {
            out.push(Incoming::Interim(t.text.clone()));
        }
        if let Some(t) = &content.input_transcription {
            out.push(Incoming::Final(t.text.clone()));
        }
        if content.generation_complete || content.turn_complete {
            out.push(Incoming::Complete);
        }
    }
    if let Some(activity) = &message.voice_activity {
        let offset = activity.offset().map(|d| d.as_secs_f64());
        if activity.is_start() {
            out.push(Incoming::Start(offset));
        } else if activity.is_end() {
            out.push(Incoming::End(offset));
        }
    }
    out
}

struct Conn {
    ws: WsStream,
    /// Temps du flux (s) du premier échantillon de cette session.
    base: f64,
    opened: Instant,
}

/// Énoncé de dictée en cours.
struct Utterance {
    id: u64,
    /// `activityStart` envoyé sur la connexion actuelle.
    started: bool,
    /// Relâché ; `activityEnd` envoyé ou à envoyer.
    released: bool,
    end_sent: bool,
    texts: Vec<String>,
    deadline: Option<Instant>,
    /// Crête de l'audio de l'appui.
    peak: f32,
}

struct Worker {
    key: String,
    config: TranscribeConfig,
    mode: Mode,
    events: mpsc::Sender<SttEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
    conn: Option<Conn>,
    connecting: Option<Connecting>,
    retry_at: Option<Instant>,
    retry_delay: Duration,
    /// Sous-titres : refus définitif de Google, plus aucune connexion.
    refused: bool,
    /// Échantillons reçus depuis le début (temps du flux).
    fed: usize,
    /// Audio récent : `recent[0]` est l'échantillon `recent_start` du flux.
    recent: VecDeque<f32>,
    recent_start: usize,
    /// Prochain échantillon à envoyer.
    sent: usize,
    // Sous-titres.
    seg: u64,
    seg_start: Option<f64>,
    seg_text: String,
    /// Fin d'énoncé reçue avant son texte.
    seg_end: Option<f64>,
    /// Échantillon du flux où commence l'énoncé en cours (renvoyé après une
    /// rotation ou une coupure).
    resume_from: usize,
    rotate: bool,
    // Dictée.
    utterance: Option<Utterance>,
    next_id: u64,
    idle_since: Instant,
}

impl Worker {
    fn new(
        key: String,
        config: TranscribeConfig,
        mode: Mode,
        events: mpsc::Sender<SttEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            key,
            config,
            mode,
            events,
            notify,
            conn: None,
            connecting: None,
            retry_at: None,
            retry_delay: Duration::from_secs(1),
            refused: false,
            fed: 0,
            recent: VecDeque::new(),
            recent_start: 0,
            sent: 0,
            seg: 0,
            seg_start: None,
            seg_text: String::new(),
            seg_end: None,
            resume_from: 0,
            rotate: false,
            utterance: None,
            next_id: 0,
            idle_since: Instant::now(),
        }
    }

    fn emit(&self, event: SttEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }

    fn connect(&mut self) {
        if self.connecting.is_none() && !self.refused {
            let setup = setup_message(&self.config, self.mode);
            self.connecting = Some(Box::pin(open(self.key.clone(), setup)));
        }
    }

    async fn run(mut self, mut rx: tmpsc::UnboundedReceiver<Cmd>) {
        if self.mode == Mode::Subtitles {
            self.connect();
        }
        loop {
            let deadline = self.next_deadline();
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(Cmd::Audio(samples)) => self.on_audio(samples).await,
                    Some(Cmd::Begin) => self.on_begin().await,
                    Some(Cmd::End) => self.on_end().await,
                    Some(Cmd::Stop) | None => break,
                },
                result = poll_connecting(&mut self.connecting) => {
                    self.connecting = None;
                    self.on_connected(result).await;
                }
                message = next_message(&mut self.conn) => self.on_message(message).await,
                () = sleep_until(deadline) => self.on_deadline().await,
            }
        }
        if let Some(mut conn) = self.conn.take() {
            let _ = conn.ws.close(None).await;
        }
    }

    /// Prochaine échéance : texte de dictée attendu, reconnexion, fermeture
    /// d'une connexion inutilisée, rotation forcée.
    fn next_deadline(&self) -> Option<Instant> {
        let mut deadlines = Vec::new();
        if let Some(u) = &self.utterance {
            deadlines.extend(u.deadline);
        }
        deadlines.extend(self.retry_at);
        if let Some(conn) = &self.conn {
            match self.mode {
                Mode::Dictation if self.utterance.is_none() => {
                    deadlines.push(self.idle_since + IDLE_CLOSE)
                }
                Mode::Subtitles => deadlines.push(conn.opened + ROTATE_FORCE),
                Mode::Dictation => {}
            }
        }
        deadlines.into_iter().min()
    }

    async fn on_audio(&mut self, samples: Vec<f32>) {
        if self.mode == Mode::Dictation && self.utterance.as_ref().is_none_or(|u| u.released) {
            // Dictée : seul l'audio de l'appui compte.
            return;
        }
        if let Some(u) = &mut self.utterance {
            u.peak = samples.iter().fold(u.peak, |p, s| p.max(s.abs()));
        }
        self.fed += samples.len();
        self.recent.extend(samples);
        let keep = KEEP_SECONDS * STT_RATE as usize;
        if self.recent.len() > keep {
            let extra = self.recent.len() - keep;
            self.recent.drain(..extra);
            self.recent_start += extra;
            self.sent = self.sent.max(self.recent_start);
            self.resume_from = self.resume_from.max(self.recent_start);
        }
        self.flush_audio(false).await;
    }

    /// Envoie l'audio en attente par blocs de 100 ms (`all` : le reste aussi).
    async fn flush_audio(&mut self, all: bool) {
        let ready = match (&self.conn, self.mode, &self.utterance) {
            (None, _, _) => false,
            (Some(_), Mode::Subtitles, _) => true,
            (Some(_), Mode::Dictation, Some(u)) => u.started,
            (Some(_), Mode::Dictation, None) => false,
        };
        if !ready {
            return;
        }
        while self.fed - self.sent >= BLOCK || (all && self.fed > self.sent) {
            let from = self.sent - self.recent_start;
            let n = (self.fed - self.sent).min(BLOCK);
            let block: Vec<f32> = self.recent.range(from..from + n).copied().collect();
            let message = protocol::audio_message(&block);
            if !self.send(message).await {
                return;
            }
            self.sent += n;
        }
    }

    /// Envoi sur la connexion ; `false` si elle est perdue.
    async fn send(&mut self, text: String) -> bool {
        let Some(conn) = &mut self.conn else {
            return false;
        };
        match conn.ws.send(Message::text(text)).await {
            Ok(()) => true,
            Err(e) => {
                let reason = redact(&e.to_string(), &self.key);
                self.lost(reason).await;
                false
            }
        }
    }

    async fn on_begin(&mut self) {
        if self.mode != Mode::Dictation {
            return;
        }
        self.next_id += 1;
        // Audio de cet appui seulement : l'ancien n'est jamais renvoyé.
        self.recent.clear();
        self.recent_start = self.fed;
        self.sent = self.fed;
        self.utterance = Some(Utterance {
            id: self.next_id,
            started: false,
            released: false,
            end_sent: false,
            texts: Vec::new(),
            deadline: None,
            peak: 0.0,
        });
        if self.conn.is_some() {
            self.start_activity().await;
        } else {
            self.connect();
        }
    }

    async fn start_activity(&mut self) {
        if self.send(activity_message(true)).await
            && let Some(u) = &mut self.utterance
        {
            u.started = true;
            let released = u.released;
            self.flush_audio(released).await;
            if released {
                self.end_activity().await;
            }
        }
    }

    async fn on_end(&mut self) {
        let Some(u) = &mut self.utterance else {
            return;
        };
        if u.released {
            return;
        }
        u.released = true;
        if u.peak < SILENT_PEAK {
            // Rien à transcrire : pas d'attente. L'activité ouverte côté
            // serveur est fermée ; sa réponse éventuelle sera ignorée.
            let (id, started) = (u.id, u.started);
            self.utterance = None;
            self.idle_since = Instant::now();
            if started {
                self.send(activity_message(false)).await;
            }
            self.emit(SttEvent::Final {
                id,
                text: String::new(),
                start: None,
                end: None,
                provisional: false,
            });
            return;
        }
        if u.started {
            self.flush_audio(true).await;
            self.end_activity().await;
        } else {
            // Connexion en cours : `activityEnd` part après l'audio gardé.
            u.deadline = Some(Instant::now() + FINAL_TIMEOUT + OPEN_TIMEOUT);
        }
    }

    async fn end_activity(&mut self) {
        if self.send(activity_message(false)).await
            && let Some(u) = &mut self.utterance
        {
            u.end_sent = true;
            u.deadline = Some(Instant::now() + FINAL_TIMEOUT);
        }
    }

    async fn on_connected(&mut self, result: Result<WsStream, OpenError>) {
        match result {
            Ok(ws) => {
                self.retry_delay = Duration::from_secs(1);
                // Le décalage du serveur part du premier échantillon envoyé.
                let first = match self.mode {
                    Mode::Subtitles => self.resume_from.max(self.recent_start),
                    Mode::Dictation => self.sent,
                };
                self.sent = first;
                self.conn = Some(Conn {
                    ws,
                    base: first as f64 / f64::from(STT_RATE),
                    opened: Instant::now(),
                });
                self.idle_since = Instant::now();
                match self.mode {
                    Mode::Subtitles => self.flush_audio(false).await,
                    Mode::Dictation if self.utterance.is_some() => self.start_activity().await,
                    Mode::Dictation => {}
                }
            }
            Err(e) => {
                if self.mode == Mode::Dictation {
                    if self.utterance.take().is_some() {
                        self.emit(SttEvent::Failed(wording::gemini(&e)));
                    }
                } else if e.permanent {
                    // Refus définitif (clé invalide…) : échec, le relais prend la suite.
                    self.refused = true;
                    self.emit(SttEvent::Failed(wording::gemini(&e)));
                } else {
                    self.emit(SttEvent::Notice(wording::retry_in(&e, self.retry_delay)));
                    self.retry_at = Some(Instant::now() + self.retry_delay);
                    self.retry_delay = (self.retry_delay * 2).min(RETRY_MAX);
                }
            }
        }
    }

    async fn on_message(&mut self, message: Option<Result<Message, String>>) {
        let text = match message {
            Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => message_text(&message),
            Some(Ok(Message::Close(frame))) => {
                let reason =
                    wording::closed_by_google(frame.map(|f| format!("{} {}", f.code, f.reason)));
                self.lost(reason).await;
                return;
            }
            Some(Ok(_)) => return,
            Some(Err(e)) => {
                self.lost(e).await;
                return;
            }
            None => {
                self.lost(wording::closed()).await;
                return;
            }
        };
        let Ok(parsed) = ServerMessage::parse(&text) else {
            return;
        };
        for item in incoming(&parsed) {
            match self.mode {
                Mode::Subtitles => self.subtitle_item(item).await,
                Mode::Dictation => self.dictation_item(item),
            }
        }
    }

    async fn subtitle_item(&mut self, item: Incoming) {
        let base = self.conn.as_ref().map_or(0.0, |c| c.base);
        match item {
            Incoming::Interim(text) => self.emit(SttEvent::Partial { id: self.seg, text }),
            Incoming::Start(offset) => {
                if !self.seg_text.is_empty() {
                    // Texte sans fin d'énoncé : publié avant le suivant.
                    self.finish_segment(None);
                }
                self.seg_start = offset.map(|o| base + o);
                self.seg_end = None;
                self.resume_from = self.stream_index(self.seg_start);
            }
            Incoming::Final(text) => {
                if !self.seg_text.is_empty() {
                    self.seg_text.push(' ');
                }
                self.seg_text.push_str(text.trim());
                if let Some(end) = self.seg_end {
                    self.finish_segment(Some(end));
                }
            }
            Incoming::End(offset) => {
                let end = offset.map(|o| base + o);
                if self.seg_text.is_empty() {
                    self.seg_end = Some(end.unwrap_or(self.fed as f64 / f64::from(STT_RATE)));
                } else {
                    self.finish_segment(end);
                }
                // Énoncé fini : l'audio d'avant n'est plus à renvoyer.
                self.resume_from = self.stream_index(end);
                if self.rotate
                    || self
                        .conn
                        .as_ref()
                        .is_some_and(|c| c.opened.elapsed() >= ROTATE_AFTER)
                {
                    self.rotate_session().await;
                }
            }
            Incoming::Complete => {}
        }
    }

    /// Échantillon du flux d'un instant (s), ou le dernier reçu.
    fn stream_index(&self, time: Option<f64>) -> usize {
        time.map_or(self.fed, |t| {
            ((t * f64::from(STT_RATE)) as usize).min(self.fed)
        })
    }

    fn finish_segment(&mut self, end: Option<f64>) {
        let text = dictation_text(&std::mem::take(&mut self.seg_text));
        let start = self.seg_start.take();
        self.emit(SttEvent::Final {
            id: self.seg,
            text,
            start,
            end,
            provisional: false,
        });
        self.seg += 1;
        self.seg_end = None;
    }

    /// Nouvelle session : l'audio depuis le début de l'énoncé en cours (ou
    /// la dernière fin d'énoncé) y est renvoyé, rien n'est perdu.
    async fn rotate_session(&mut self) {
        self.rotate = false;
        if let Some(mut conn) = self.conn.take() {
            let _ = conn.ws.close(None).await;
        }
        self.sent = self.resume_from.max(self.recent_start);
        self.emit(SttEvent::Notice(
            tr!(
                "Gemini : nouvelle session (limite de 10 min)",
                "Gemini: new session (10 min limit)",
                "Gemini：新会话（10 分钟上限）",
            )
            .into(),
        ));
        self.connect();
    }

    fn dictation_item(&mut self, item: Incoming) {
        let Some(u) = &mut self.utterance else {
            return;
        };
        let id = u.id;
        match item {
            Incoming::Interim(text) => self.emit(SttEvent::Partial { id, text }),
            Incoming::Final(text) => u.texts.push(text),
            Incoming::Complete if u.end_sent => self.finish_utterance(),
            _ => {}
        }
    }

    fn finish_utterance(&mut self) {
        if let Some(u) = self.utterance.take() {
            self.idle_since = Instant::now();
            self.emit(SttEvent::Final {
                id: u.id,
                text: dictation_text(&u.texts.join(" ")),
                start: None,
                end: None,
                provisional: false,
            });
        }
    }

    async fn on_deadline(&mut self) {
        let now = Instant::now();
        if let Some(u) = &self.utterance
            && u.deadline.is_some_and(|d| d <= now)
        {
            if u.texts.is_empty() {
                self.utterance = None;
                self.emit(SttEvent::Failed(
                    tr!(
                        "Gemini : pas de texte reçu dans les 3 s après le relâchement",
                        "Gemini: no text received within 3 s of letting go",
                        "Gemini：松开后 3 秒内未收到文本",
                    )
                    .into(),
                ));
            } else {
                self.finish_utterance();
            }
            return;
        }
        if self.retry_at.is_some_and(|t| t <= now) {
            self.retry_at = None;
            self.connect();
            return;
        }
        let Some(conn) = &self.conn else {
            return;
        };
        match self.mode {
            Mode::Dictation if self.utterance.is_none() && self.idle_since + IDLE_CLOSE <= now => {
                if let Some(mut conn) = self.conn.take() {
                    let _ = conn.ws.close(None).await;
                }
            }
            Mode::Subtitles if conn.opened + ROTATE_FORCE <= now => {
                // Pas de fin d'énoncé depuis 40 s : rotation d'office.
                if !self.seg_text.is_empty() {
                    self.finish_segment(None);
                }
                self.rotate_session().await;
            }
            _ => {}
        }
    }

    /// Connexion perdue : dictée → l'énoncé en cours échoue ; sous-titres →
    /// reconnexion, l'audio de l'énoncé en cours est renvoyé.
    async fn lost(&mut self, reason: String) {
        self.conn = None;
        match self.mode {
            Mode::Dictation => {
                if self.utterance.take().is_some() {
                    self.emit(SttEvent::Failed(wording::connection_lost(&reason)));
                }
            }
            Mode::Subtitles => {
                self.emit(SttEvent::Notice(wording::connection_lost_reconnecting(
                    &reason,
                )));
                self.sent = self.resume_from.max(self.recent_start);
                self.retry_at = Some(Instant::now() + self.retry_delay);
                self.retry_delay = (self.retry_delay * 2).min(RETRY_MAX);
            }
        }
    }
}

/// Texte JSON d'une trame (texte ou binaire).
pub(crate) fn message_text(message: &Message) -> String {
    match message {
        Message::Text(text) => text.to_string(),
        Message::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        _ => String::new(),
    }
}

async fn poll_connecting(connecting: &mut Option<Connecting>) -> Result<WsStream, OpenError> {
    match connecting {
        Some(future) => future.await,
        None => std::future::pending().await,
    }
}

async fn next_message(conn: &mut Option<Conn>) -> Option<Result<Message, String>> {
    match conn {
        Some(conn) => conn.ws.next().await.map(|r| r.map_err(|e| e.to_string())),
        None => std::future::pending().await,
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::serve_setup;
    use serde_json::Value;

    #[tokio::test]
    async fn only_a_refused_key_or_setup_is_permanent() {
        let refused = open_to_owned(serve_setup(Err((1007, "API key not valid."))).await)
            .await
            .unwrap_err();
        assert!(refused.permanent, "{refused}");
        assert_eq!(refused.message, "refus 1007 : API key not valid.");
        // Erreur interne de Google : passagère, nouvel essai.
        let internal = open_to_owned(serve_setup(Err((1011, "Internal error"))).await)
            .await
            .unwrap_err();
        assert!(!internal.permanent, "{internal}");
        assert!(
            open_to_owned(serve_setup(Ok(r#"{"setupComplete": {}}"#)).await)
                .await
                .is_ok()
        );
    }

    async fn open_to_owned(url: String) -> Result<WsStream, OpenError> {
        open_to(
            &url,
            "cle-de-test".into(),
            r#"{"setup": {}}"#.into(),
            OPEN_TIMEOUT,
        )
        .await
    }

    #[tokio::test]
    async fn a_silent_server_fails_the_opening_in_time() {
        let limit = Duration::from_millis(200);
        let open = |url: String| async move {
            let t = std::time::Instant::now();
            let e = open_to(&url, "cle-de-test".into(), r#"{"setup": {}}"#.into(), limit)
                .await
                .unwrap_err();
            assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
            assert!(!e.permanent, "{e}");
            e.message
        };
        // Connexion TCP acceptée, puis plus rien (pas de montée en WebSocket).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        assert_eq!(open(url).await, "pas de réponse à la connexion en 0,2 s");
        // WebSocket ouvert, setup reçu, jamais de `setupComplete`.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _setup = ws.next().await;
            std::future::pending::<()>().await;
        });
        assert_eq!(open(url).await, "pas de réponse au setup en 0,2 s");
    }

    fn config() -> TranscribeConfig {
        TranscribeConfig {
            model: "gemini-3.5-transcribe-live".into(),
            languages: vec!["fr-FR".into()],
            smart: false,
        }
    }

    #[test]
    fn setup_matches_the_spike() {
        let subtitles: Value =
            serde_json::from_str(&setup_message(&config(), Mode::Subtitles)).unwrap();
        assert_eq!(
            subtitles,
            json!({"setup": {
                "model": "models/gemini-3.5-transcribe-live",
                "generationConfig": {"responseModalities": ["TEXT"]},
                "inputAudioTranscription": {"languageCodes": ["fr-FR"], "mode": "VERBATIM"},
            }})
        );
        let mut smart = config();
        smart.smart = true;
        smart.languages.clear();
        let dictation: Value =
            serde_json::from_str(&setup_message(&smart, Mode::Dictation)).unwrap();
        assert_eq!(
            dictation["setup"]["inputAudioTranscription"]["mode"],
            "SMART"
        );
        assert_eq!(
            dictation["setup"]["inputAudioTranscription"]["languageCodes"],
            json!([])
        );
        assert_eq!(
            dictation["setup"]["realtimeInputConfig"],
            json!({"automaticActivityDetection": {"disabled": true}})
        );
        assert!(dictation["setup"].get("realtimeInput").is_none());
    }

    #[test]
    fn activity_messages() {
        assert_eq!(
            activity_message(true),
            r#"{"realtimeInput":{"activityStart":{}}}"#
        );
        assert_eq!(
            activity_message(false),
            r#"{"realtimeInput":{"activityEnd":{}}}"#
        );
    }

    #[test]
    fn incoming_items_in_server_order() {
        let parse = |s: &str| incoming(&ServerMessage::parse(s).unwrap());
        assert_eq!(
            parse(
                r#"{"serverContent": {"inputTranscription": {"text": "vont troubler la douceur de leur vie."}}}"#
            ),
            [Incoming::Final(
                "vont troubler la douceur de leur vie.".into()
            )]
        );
        assert_eq!(
            parse(r#"{"serverContent": {"generationComplete": true}}"#),
            [Incoming::Complete]
        );
        assert_eq!(
            parse(
                r#"{"serverContent": {}, "voiceActivity": {"type": "ACTIVITY_END", "audioOffset": "3.360s"}}"#
            ),
            [Incoming::End(Some(3.36))]
        );
    }
}
