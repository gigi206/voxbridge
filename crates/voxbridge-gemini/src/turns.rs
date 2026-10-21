//! Transcription Gemini en direct par tours découpés côté client (sous-titres
//! d'une parole continue). Le découpage vient de l'appelant (détection locale
//! de la parole) : [`GeminiTurns::start`] et [`GeminiTurns::end`] donnent les
//! bornes de chaque tour en échantillons du flux.
//!
//! Constats du 2026-10-19 (sonde `probe_transcribe`, `gemini-3.5-transcribe-live`) :
//! - détection du serveur sur une parole continue : rien du tout sur un
//!   extrait, ou ≈ 10 s perdues après une fin d'énoncé ; réglages de
//!   sensibilité sans effet utile ;
//! - tours manuels enchaînés (`activityEnd` puis `activityStart` aussitôt) :
//!   un tour sur deux perdu ; avec 0,2 s d'écart : tours fusionnés en un seul,
//!   texte à la toute fin, le son de l'écart perdu ;
//! - ce qui marche : attendre le texte du tour (`generationComplete`, 0,25 à
//!   0,8 s après `activityEnd`) avant d'ouvrir le suivant, le son arrivé
//!   entre-temps étant gardé puis envoyé : tout le texte revient.
//!
//! Un seul tour est donc ouvert à la fois chez Google ; les suivants attendent
//! dans une file. Les bornes des segments sont celles de l'appelant (exactes).

use std::collections::VecDeque;
use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc as tmpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use voxbridge_core::stt::{STT_RATE, SttEvent, dictation_text};

use crate::protocol::{self, ServerMessage};
use crate::session::{WsStream, redact};
use crate::stt::{
    Incoming, Mode, OpenError, TranscribeConfig, activity_message, incoming, message_text, open,
    setup_message,
};

const RATE: usize = STT_RATE as usize;
/// Bloc envoyé : 100 ms.
const BLOCK: usize = RATE / 10;
/// Attente du texte d'un tour après son `activityEnd` (mesuré : 0,25-0,8 s).
const FINAL_TIMEOUT: Duration = Duration::from_secs(3);
/// Connexion fermée après ce délai sans tour (le serveur ferme à 60 s).
const IDLE_CLOSE: Duration = Duration::from_secs(50);
/// Nouvelle session entre deux tours passé ce délai (limite de 10 min).
const ROTATE_AFTER: Duration = Duration::from_secs(8 * 60);
/// Audio gardé (tours en attente, renvoi après une coupure).
const KEEP_SECONDS: usize = 90;
const KEEP: usize = KEEP_SECONDS * RATE;
/// Connexion figée : tour ouvert sans aucun message du serveur. Google répond
/// à chaque `activityStart` en 10 ms (`voiceActivity`), bruit sans texte
/// compris (sonde du 2026-10-21) ; le tour repart sur une nouvelle connexion.
const STALL_TIMEOUT: Duration = Duration::from_secs(3);
/// Envoi d'un message : au-delà, connexion tenue pour perdue (un envoi bloqué
/// sur une connexion morte empêcherait aussi le chien de garde).
const SEND_TIMEOUT: Duration = Duration::from_secs(3);
/// Reconnexion après une coupure : 1 s, puis doublé jusqu'à 30 s.
const RETRY_MAX: Duration = Duration::from_secs(30);

/// Ce que la file demande au pilote réseau.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    Connect,
    Start,
    End,
    /// Audio du flux à envoyer (échantillons).
    Audio(Range<usize>),
    Emit(SttEvent),
    /// Connexion figée : à lâcher ; le tour est renvoyé sur la suivante,
    /// ouverte tout de suite (`Connect`) ou après `wait` (figées de suite).
    Stalled {
        wait: Option<Duration>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Pas encore ouvert chez Google.
    Waiting,
    /// `activityStart` envoyé, audio en cours d'envoi.
    Open,
    /// `activityEnd` envoyé, texte attendu.
    Ended,
}

#[derive(Debug)]
struct Turn {
    id: u64,
    start: usize,
    end: Option<usize>,
    phase: Phase,
    texts: Vec<String>,
    ended_at: Option<Instant>,
    /// `activityStart` envoyé à cet instant sur la connexion actuelle.
    opened_at: Option<Instant>,
    /// Un message du serveur est arrivé depuis.
    heard: bool,
}

/// File des tours : logique pure, sans réseau (testée seule).
#[derive(Debug, Default)]
pub(crate) struct Turns {
    turns: VecDeque<Turn>,
    next_id: u64,
    /// Échantillons reçus de l'appelant.
    fed: usize,
    /// Prochain échantillon à envoyer.
    sent: usize,
    connected: bool,
    connecting: bool,
    /// Pas de connexion avant cet instant (attente après un échec).
    retry_at: Option<Instant>,
    /// Connexions figées de suite (remis à zéro au premier message du serveur).
    stalls: u32,
}

impl Turns {
    pub(crate) fn audio(&mut self, n: usize, now: Instant) -> Vec<Action> {
        self.fed += n;
        self.pump(now)
    }

    /// Nouveau tour à l'échantillon `at` ; un tour encore ouvert finit là.
    pub(crate) fn start(&mut self, at: usize, now: Instant) -> Vec<Action> {
        if let Some(last) = self.turns.back_mut()
            && last.end.is_none()
        {
            last.end = Some(at.max(last.start));
        }
        self.turns.push_back(Turn {
            id: self.next_id,
            start: at,
            end: None,
            phase: Phase::Waiting,
            texts: Vec::new(),
            ended_at: None,
            opened_at: None,
            heard: false,
        });
        self.next_id += 1;
        self.pump(now)
    }

    /// Fin du tour ouvert à l'échantillon `at`.
    pub(crate) fn end(&mut self, at: usize, now: Instant) -> Vec<Action> {
        if let Some(last) = self.turns.back_mut()
            && last.end.is_none()
        {
            last.end = Some(at.max(last.start));
        }
        self.pump(now)
    }

    pub(crate) fn connected(&mut self, now: Instant) -> Vec<Action> {
        self.connected = true;
        self.connecting = false;
        self.retry_at = None;
        self.pump(now)
    }

    /// Ouverture échouée : nouvel essai à `retry_at`.
    pub(crate) fn connect_failed(&mut self, retry_at: Instant) {
        self.connecting = false;
        self.retry_at = Some(retry_at);
    }

    /// Connexion perdue (ou fermée exprès) : le tour en cours chez Google
    /// sera renvoyé en entier sur la prochaine.
    pub(crate) fn lost(&mut self, retry_at: Option<Instant>) {
        self.connected = false;
        self.connecting = false;
        self.retry_at = retry_at;
        if let Some(front) = self.turns.front_mut()
            && front.phase != Phase::Waiting
        {
            front.phase = Phase::Waiting;
            front.texts.clear();
            front.ended_at = None;
            front.opened_at = None;
            front.heard = false;
        }
    }

    /// Message du serveur, quel qu'il soit : la connexion répond.
    pub(crate) fn heard(&mut self) {
        self.stalls = 0;
        if let Some(front) = self.turns.front_mut()
            && front.phase != Phase::Waiting
        {
            front.heard = true;
        }
    }

    pub(crate) fn message(&mut self, item: Incoming, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(front) = self.turns.front_mut() else {
            return out;
        };
        match item {
            Incoming::Interim(text) if front.phase != Phase::Waiting => {
                out.push(Action::Emit(SttEvent::Partial { id: front.id, text }));
            }
            Incoming::Final(text) if front.phase != Phase::Waiting => front.texts.push(text),
            Incoming::Complete if front.phase == Phase::Ended => {
                out.push(self.finish());
                out.extend(self.pump(now));
            }
            _ => {}
        }
        out
    }

    /// Connexion figée : abandonnée, le tour repart sur une nouvelle. Texte
    /// d'un tour jamais venu (connexion qui répond) : le tour est clos avec ce
    /// qui est arrivé.
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<Action> {
        if self.stall_due().is_some_and(|d| d <= now) {
            // Une connexion figée : nouvel essai aussitôt ; Google muet sur
            // plusieurs de suite : 1 s, puis doublé jusqu'à 30 s.
            self.stalls = self.stalls.saturating_add(1);
            let wait = (self.stalls > 1).then(|| {
                (Duration::from_secs(1) * 2u32.pow((self.stalls - 2).min(5))).min(RETRY_MAX)
            });
            self.lost(wait.map(|w| now + w));
            let mut out = vec![Action::Stalled { wait }];
            out.extend(self.pump(now));
            return out;
        }
        let late = self.turns.front().is_some_and(|t| {
            t.phase == Phase::Ended && t.ended_at.is_some_and(|e| e + FINAL_TIMEOUT <= now)
        });
        let mut out = Vec::new();
        if late {
            out.push(self.finish());
        }
        out.extend(self.pump(now));
        out
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let final_due = self
            .turns
            .front()
            .filter(|t| t.phase == Phase::Ended)
            .and_then(|t| t.ended_at)
            .map(|e| e + FINAL_TIMEOUT);
        [final_due, self.stall_due(), self.retry_at]
            .into_iter()
            .flatten()
            .min()
    }

    fn stall_due(&self) -> Option<Instant> {
        self.turns
            .front()
            .filter(|t| !t.heard)
            .and_then(|t| t.opened_at)
            .map(|o| o + STALL_TIMEOUT)
    }

    /// Aucun tour ouvert ni en attente de texte chez Google.
    pub(crate) fn between_turns(&self) -> bool {
        self.turns.front().is_none_or(|t| t.phase == Phase::Waiting)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    fn finish(&mut self) -> Action {
        let turn = self.turns.pop_front().expect("tour en tête");
        let seconds = |s: usize| s as f64 / RATE as f64;
        Action::Emit(SttEvent::Final {
            id: turn.id,
            text: dictation_text(&turn.texts.join(" ")),
            start: Some(seconds(turn.start)),
            end: turn.end.map(seconds),
            provisional: false,
        })
    }

    /// Tours en attente sans son à envoyer (son plus gardé après une longue
    /// coupure, ou tour vide) : clos sans texte, sans passer par Google, qui
    /// ferme la connexion (1007 « Precondition check failed ») après un tour
    /// sans son (vu le 2026-10-20, une fois par tour).
    fn drop_soundless(&mut self) -> Vec<Action> {
        let kept = self.fed.saturating_sub(KEEP);
        let mut lost = 0;
        let mut out = Vec::new();
        while let Some(front) = self.turns.front()
            && front.phase == Phase::Waiting
            && let Some(end) = front.end
            && end <= front.start.max(kept)
        {
            lost += end - front.start;
            out.push(self.finish());
        }
        if lost > 0 {
            out.push(Action::Emit(SttEvent::Notice(format!(
                "Gemini : {:.0} s de parole perdus (coupure trop longue)",
                lost as f64 / RATE as f64
            ))));
        }
        out
    }

    /// Fait avancer le tour de tête : ouverture, audio, fermeture.
    fn pump(&mut self, now: Instant) -> Vec<Action> {
        let mut out = self.drop_soundless();
        if self.turns.is_empty() {
            return out;
        }
        if !self.connected {
            if !self.connecting && self.retry_at.is_none_or(|t| t <= now) {
                self.connecting = true;
                self.retry_at = None;
                out.push(Action::Connect);
            }
            return out;
        }
        let front = self.turns.front_mut().expect("file non vide");
        if front.phase == Phase::Waiting {
            out.push(Action::Start);
            front.phase = Phase::Open;
            front.opened_at = Some(now);
            // Son plus gardé : envoi depuis le plus ancien encore là.
            self.sent = front.start.max(self.fed.saturating_sub(KEEP));
        }
        if front.phase == Phase::Open {
            let limit = front.end.unwrap_or(self.fed).min(self.fed);
            if limit > self.sent {
                out.push(Action::Audio(self.sent..limit));
                self.sent = limit;
            }
            if front.end.is_some_and(|end| self.sent >= end) {
                out.push(Action::End);
                front.phase = Phase::Ended;
                front.ended_at = Some(now);
            }
        }
        out
    }
}

enum Cmd {
    Audio(Vec<f32>),
    Start(usize),
    End(usize),
    Stop,
}

/// Transcription par tours dans son propre thread (runtime tokio).
pub struct GeminiTurns {
    tx: tmpsc::UnboundedSender<Cmd>,
}

impl GeminiTurns {
    /// Démarre le moteur ; la connexion s'ouvre au premier tour. Les
    /// événements arrivent sur `events`, suivis d'un appel à `notify`.
    pub fn spawn(
        api_key: String,
        config: TranscribeConfig,
        events: mpsc::Sender<SttEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = tmpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("gemini-tours".into())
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
                let driver = Driver::new(api_key, config, events, notify);
                runtime.block_on(driver.run(rx));
            })?;
        Ok(Self { tx })
    }

    /// Audio mono 16 kHz (blocs de toute taille), en continu.
    pub fn audio(&self, samples: &[f32]) {
        let _ = self.tx.send(Cmd::Audio(samples.to_vec()));
    }

    /// Début d'un tour de parole à l'échantillon `at` du flux.
    pub fn start(&self, at: usize) {
        let _ = self.tx.send(Cmd::Start(at));
    }

    /// Fin du tour en cours à l'échantillon `at` du flux.
    pub fn end(&self, at: usize) {
        let _ = self.tx.send(Cmd::End(at));
    }
}

impl Drop for GeminiTurns {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
    }
}

type Connecting = Pin<Box<dyn Future<Output = Result<WsStream, OpenError>>>>;

struct Conn {
    ws: WsStream,
    opened: Instant,
}

/// Pilote réseau de la file : connexion, envois, réception.
struct Driver {
    key: String,
    setup: String,
    events: mpsc::Sender<SttEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
    turns: Turns,
    conn: Option<Conn>,
    connecting: Option<Connecting>,
    retry_delay: Duration,
    /// Refus définitif de Google : plus aucune connexion.
    refused: bool,
    recent: VecDeque<f32>,
    recent_start: usize,
    idle_since: Instant,
}

impl Driver {
    fn new(
        key: String,
        config: TranscribeConfig,
        events: mpsc::Sender<SttEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            key,
            // Même setup que la dictée : détection du serveur coupée.
            setup: setup_message(&config, Mode::Dictation),
            events,
            notify,
            turns: Turns::default(),
            conn: None,
            connecting: None,
            retry_delay: Duration::from_secs(1),
            refused: false,
            recent: VecDeque::new(),
            recent_start: 0,
            idle_since: Instant::now(),
        }
    }

    async fn run(mut self, mut rx: tmpsc::UnboundedReceiver<Cmd>) {
        loop {
            let deadline = self.next_deadline();
            // Dans l'ordre : un message déjà arrivé (écho d'un `activityStart`
            // resté en attente pendant un long envoi) passe avant l'échéance du
            // chien de garde.
            let actions = tokio::select! {
                biased;
                cmd = rx.recv() => match cmd {
                    Some(Cmd::Audio(samples)) => {
                        let n = samples.len();
                        self.keep(samples);
                        self.turns.audio(n, Instant::now())
                    }
                    Some(Cmd::Start(at)) => self.turns.start(at, Instant::now()),
                    Some(Cmd::End(at)) => self.turns.end(at, Instant::now()),
                    Some(Cmd::Stop) | None => break,
                },
                result = poll_connecting(&mut self.connecting) => {
                    self.connecting = None;
                    self.on_connected(result)
                }
                message = next_message(&mut self.conn) => self.on_message(message),
                () = sleep_until(deadline) => self.on_deadline().await,
            };
            self.apply(actions).await;
        }
        if let Some(mut conn) = self.conn.take() {
            let _ = conn.ws.close(None).await;
        }
    }

    fn emit(&self, event: SttEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }

    fn keep(&mut self, samples: Vec<f32>) {
        self.recent.extend(samples);
        if self.recent.len() > KEEP {
            let extra = self.recent.len() - KEEP;
            self.recent.drain(..extra);
            self.recent_start += extra;
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let mut deadlines: Vec<Instant> = self.turns.next_deadline().into_iter().collect();
        if let Some(conn) = &self.conn
            && self.turns.between_turns()
        {
            deadlines.push(if self.turns.is_empty() {
                (self.idle_since + IDLE_CLOSE).min(conn.opened + ROTATE_AFTER)
            } else {
                conn.opened + ROTATE_AFTER
            });
        }
        deadlines.into_iter().min()
    }

    async fn on_deadline(&mut self) -> Vec<Action> {
        let now = Instant::now();
        let rotate = self.conn.as_ref().is_some_and(|c| {
            self.turns.between_turns()
                && (c.opened + ROTATE_AFTER <= now
                    || (self.turns.is_empty() && self.idle_since + IDLE_CLOSE <= now))
        });
        if rotate && let Some(mut conn) = self.conn.take() {
            // Entre deux tours : rien à renvoyer, la prochaine connexion
            // s'ouvrira avec le prochain tour.
            let _ = conn.ws.close(None).await;
            self.turns.lost(None);
        }
        self.turns.tick(now)
    }

    fn on_connected(&mut self, result: Result<WsStream, OpenError>) -> Vec<Action> {
        let now = Instant::now();
        match result {
            Ok(ws) => {
                self.retry_delay = Duration::from_secs(1);
                self.conn = Some(Conn { ws, opened: now });
                self.turns.connected(now)
            }
            Err(e) if e.permanent => {
                // Refus définitif (clé invalide…) : échec, le relais prend la suite.
                self.refused = true;
                self.emit(SttEvent::Failed(format!("Gemini : {e}")));
                self.turns.connect_failed(now + RETRY_MAX);
                Vec::new()
            }
            Err(e) => {
                self.emit(SttEvent::Notice(format!(
                    "Gemini : {e} ; nouvel essai dans {} s",
                    self.retry_delay.as_secs()
                )));
                self.turns.connect_failed(now + self.retry_delay);
                self.retry_delay = (self.retry_delay * 2).min(RETRY_MAX);
                Vec::new()
            }
        }
    }

    fn on_message(&mut self, message: Option<Result<Message, String>>) -> Vec<Action> {
        let now = Instant::now();
        let text = match message {
            Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => {
                self.turns.heard();
                message_text(&message)
            }
            Some(Ok(Message::Close(frame))) => {
                let reason = frame.map_or("fermée par Google".to_owned(), |f| {
                    format!("fermée par Google ({} {})", f.code, f.reason)
                });
                return self.on_lost(reason);
            }
            Some(Ok(_)) => return Vec::new(),
            Some(Err(e)) => return self.on_lost(redact(&e, &self.key)),
            None => return self.on_lost("connexion fermée".to_owned()),
        };
        let Ok(parsed) = ServerMessage::parse(&text) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in incoming(&parsed) {
            out.extend(self.turns.message(item, now));
        }
        if self.turns.is_empty() {
            self.idle_since = now;
        }
        out
    }

    /// Connexion perdue : un tour en cours est renvoyé sur la suivante ;
    /// sans tour, elle ne se rouvre qu'au prochain.
    fn on_lost(&mut self, reason: String) -> Vec<Action> {
        self.conn = None;
        if self.turns.between_turns() {
            self.turns.lost(None);
            return self.turns.tick(Instant::now());
        }
        self.emit(SttEvent::Notice(format!(
            "Gemini : connexion {reason} ; reconnexion"
        )));
        self.turns.lost(Some(Instant::now() + self.retry_delay));
        self.retry_delay = (self.retry_delay * 2).min(RETRY_MAX);
        Vec::new()
    }

    async fn apply(&mut self, actions: Vec<Action>) {
        for action in actions {
            let ok = match action {
                Action::Connect => {
                    if self.connecting.is_none() && !self.refused {
                        self.connecting =
                            Some(Box::pin(open(self.key.clone(), self.setup.clone())));
                    }
                    true
                }
                Action::Start => self.send(activity_message(true)).await,
                Action::End => self.send(activity_message(false)).await,
                Action::Audio(range) => self.send_audio(range).await,
                Action::Emit(event) => {
                    self.emit(event);
                    true
                }
                Action::Stalled { wait } => {
                    // Lâchée sans fermeture propre (qui pourrait bloquer).
                    self.conn = None;
                    self.emit(SttEvent::Notice(format!(
                        "Gemini : aucune réponse {} s après le début du tour ; {}",
                        STALL_TIMEOUT.as_secs(),
                        wait.map_or("reconnexion".to_owned(), |w| format!(
                            "nouvel essai dans {} s",
                            w.as_secs()
                        ))
                    )));
                    true
                }
            };
            if !ok {
                // Connexion perdue pendant l'envoi : la file reprend le tour.
                let next = self.on_lost("perdue pendant l'envoi".to_owned());
                Box::pin(self.apply(next)).await;
                return;
            }
        }
    }

    async fn send_audio(&mut self, range: Range<usize>) -> bool {
        let from = range.start.max(self.recent_start);
        let to = range.end.min(self.recent_start + self.recent.len());
        let mut at = from;
        while at < to {
            let n = (to - at).min(BLOCK);
            let block: Vec<f32> = self
                .recent
                .range(at - self.recent_start..at - self.recent_start + n)
                .copied()
                .collect();
            if !self.send(protocol::audio_message(&block)).await {
                return false;
            }
            at += n;
        }
        true
    }

    async fn send(&mut self, text: String) -> bool {
        let Some(conn) = &mut self.conn else {
            return false;
        };
        matches!(
            tokio::time::timeout(SEND_TIMEOUT, conn.ws.send(Message::text(text))).await,
            Ok(Ok(()))
        )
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

    fn s(seconds: f64) -> usize {
        (seconds * RATE as f64) as usize
    }

    fn connect(t: &mut Turns, now: Instant) {
        assert_eq!(t.start(0, now), vec![Action::Connect]);
        assert_eq!(t.connected(now), vec![Action::Start]);
    }

    #[test]
    fn a_turn_is_sent_then_closed_and_its_text_carries_its_bounds() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        assert_eq!(t.audio(s(1.0), now), vec![Action::Audio(0..s(1.0))]);
        // Fin signalée après coup (détection locale) : audio déjà là.
        assert_eq!(t.audio(s(0.5), now), vec![Action::Audio(s(1.0)..s(1.5))]);
        assert_eq!(t.end(s(1.2), now), vec![Action::End]);
        assert_eq!(
            t.message(Incoming::Interim("bon".into()), now),
            vec![Action::Emit(SttEvent::Partial {
                id: 0,
                text: "bon".into()
            })]
        );
        assert!(
            t.message(Incoming::Final("Bonjour.".into()), now)
                .is_empty()
        );
        assert_eq!(
            t.message(Incoming::Complete, now),
            vec![Action::Emit(SttEvent::Final {
                id: 0,
                text: "Bonjour.".into(),
                start: Some(0.0),
                end: Some(1.2),
                provisional: false,
            })]
        );
        assert!(t.is_empty());
    }

    #[test]
    fn the_next_turn_waits_for_the_text_of_the_previous_one() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(2.0), now);
        // Fin du 1er tour et début du 2e aussitôt (parole continue).
        assert_eq!(t.end(s(2.0), now), vec![Action::End]);
        assert!(t.start(s(2.0), now).is_empty());
        // Le son du 2e tour s'accumule sans partir.
        assert!(t.audio(s(0.3), now).is_empty());
        let done = t.message(Incoming::Complete, now);
        assert_eq!(done.len(), 3);
        assert!(matches!(
            done[0],
            Action::Emit(SttEvent::Final { id: 0, .. })
        ));
        // Puis le 2e tour s'ouvre et part depuis son début, son gardé compris.
        assert_eq!(&done[1..], &[Action::Start, Action::Audio(s(2.0)..s(2.3))]);
    }

    #[test]
    fn a_new_start_closes_an_unfinished_turn() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        assert_eq!(t.start(s(1.0), now), vec![Action::End]);
        let done = t.message(Incoming::Complete, now);
        assert!(matches!(
            done[0],
            Action::Emit(SttEvent::Final { id: 0, end: Some(e), .. }) if e == 1.0
        ));
    }

    #[test]
    fn a_lost_connection_resends_the_whole_turn() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        t.message(Incoming::Final("perdu".into()), now);
        t.lost(None);
        assert_eq!(t.audio(s(0.2), now), vec![Action::Connect]);
        assert_eq!(
            t.connected(now),
            vec![Action::Start, Action::Audio(0..s(1.2))]
        );
        // L'ancien texte n'est pas recollé au nouveau.
        t.end(s(1.2), now);
        t.message(Incoming::Final("retrouvé".into()), now);
        assert!(matches!(
            &t.message(Incoming::Complete, now)[0],
            Action::Emit(SttEvent::Final { text, .. }) if text == "retrouvé"
        ));
    }

    #[test]
    fn a_missing_text_closes_the_turn_after_the_timeout_and_retries_wait() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        // Bruit sans texte : Google confirme le tour (`voiceActivity`), rien de plus.
        t.heard();
        t.audio(s(1.0), now);
        t.end(s(1.0), now);
        assert_eq!(t.next_deadline(), Some(now + FINAL_TIMEOUT));
        assert!(t.tick(now + Duration::from_secs(1)).is_empty());
        assert!(matches!(
            &t.tick(now + FINAL_TIMEOUT)[0],
            Action::Emit(SttEvent::Final { text, .. }) if text.is_empty()
        ));
        // Échec d'ouverture : pas de nouvel essai avant l'heure.
        let mut u = Turns::default();
        assert_eq!(u.start(0, now), vec![Action::Connect]);
        u.connect_failed(now + Duration::from_secs(2));
        assert!(u.audio(10, now + Duration::from_secs(1)).is_empty());
        assert_eq!(u.tick(now + Duration::from_secs(2)), vec![Action::Connect]);
    }

    #[test]
    fn a_silent_connection_is_dropped_and_the_turn_resent() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        // Rien du serveur, pas même l'écho de l'`activityStart`.
        assert_eq!(t.next_deadline(), Some(now + STALL_TIMEOUT));
        assert!(t.tick(now + Duration::from_secs(2)).is_empty());
        let later = now + STALL_TIMEOUT;
        assert_eq!(
            t.tick(later),
            vec![Action::Stalled { wait: None }, Action::Connect]
        );
        assert!(t.audio(s(0.5), later).is_empty());
        assert_eq!(
            t.connected(later),
            vec![Action::Start, Action::Audio(0..s(1.5))]
        );
        // La nouvelle connexion répond : plus d'échéance.
        t.heard();
        assert_eq!(t.next_deadline(), None);
    }

    #[test]
    fn turns_without_sound_left_are_closed_without_google() {
        let now = Instant::now();
        let mut t = Turns::default();
        assert_eq!(t.start(0, now), vec![Action::Connect]);
        // Coupure longue : la connexion ne revient pas avant 2 min.
        let back = now + Duration::from_secs(120);
        t.connect_failed(back);
        t.audio(s(5.0), now);
        t.end(s(5.0), now);
        // Tour vide (début et fin au même échantillon).
        t.start(s(6.0), now);
        t.end(s(6.0), now);
        t.audio(s(7.0), now);
        t.start(s(8.0), now);
        t.end(s(12.0), now);
        // 100 s reçues, 90 gardées : le 1er tour n'a plus de son.
        let out = t.audio(s(88.0), now);
        assert!(
            matches!(
                &out[..],
                [
                    Action::Emit(SttEvent::Final { id: 0, text: a, .. }),
                    Action::Emit(SttEvent::Final { id: 1, text: b, .. }),
                    Action::Emit(SttEvent::Notice(m)),
                ] if a.is_empty() && b.is_empty()
                    && m == "Gemini : 5 s de parole perdus (coupure trop longue)"
            ),
            "{out:?}"
        );
        // Le 3e tour part depuis le plus ancien son gardé.
        assert_eq!(t.tick(back), vec![Action::Connect]);
        assert_eq!(
            t.connected(back),
            vec![Action::Start, Action::Audio(s(10.0)..s(12.0)), Action::End]
        );
    }

    #[test]
    fn a_server_silent_on_every_connection_is_retried_less_and_less_often() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        let mut at = now + STALL_TIMEOUT;
        assert_eq!(
            t.tick(at),
            vec![Action::Stalled { wait: None }, Action::Connect]
        );
        // Setup accepté puis rien, à chaque connexion (panne du 2026-10-20).
        for wait in [1, 2, 4] {
            t.connected(at);
            at += STALL_TIMEOUT;
            let wait = Duration::from_secs(wait);
            assert_eq!(t.tick(at), vec![Action::Stalled { wait: Some(wait) }]);
            assert_eq!(t.next_deadline(), Some(at + wait));
            at += wait;
            assert_eq!(t.tick(at), vec![Action::Connect]);
        }
        // Longue panne : 30 s au plus, sans dépassement.
        for _ in 0..40 {
            t.connected(at);
            at += STALL_TIMEOUT;
            let out = t.tick(at);
            assert!(
                matches!(out[..], [Action::Stalled { wait: Some(w) }] if w <= RETRY_MAX),
                "{out:?}"
            );
            at += RETRY_MAX;
            t.tick(at);
        }
        assert_eq!(t.stalls, 44);
        // Google répond de nouveau : la série repart de zéro.
        t.connected(at);
        t.heard();
        t.end(s(1.0), at);
        t.message(Incoming::Complete, at);
        t.start(s(2.0), at);
        t.audio(s(1.0), at);
        at += STALL_TIMEOUT;
        assert_eq!(
            t.tick(at),
            vec![Action::Stalled { wait: None }, Action::Connect]
        );
    }
}
