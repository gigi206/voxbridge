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
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use tokio::sync::mpsc as tmpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use voxbridge_core::stt::{STT_RATE, SttEvent, dictation_text};
use voxbridge_core::text::join_all;

use crate::live::{
    self, BLOCK, Backoff, Connecting, FINAL_TIMEOUT, IDLE_CLOSE, Incoming, KEEP_SECONDS, OpenError,
    RETRY_MAX, ROTATE_AFTER, Refusals, Refused, incoming, message_text, next_message,
    poll_connecting, sleep_until,
};
use crate::protocol::{self, ServerMessage, WS_ENDPOINT};
use crate::reconnect::Outage;
use crate::session::WsStream;
use crate::stt::{Mode, TranscribeConfig, activity_message, setup_message};
use crate::wording;

const RATE: usize = STT_RATE as usize;
const KEEP: usize = KEEP_SECONDS * RATE;
/// Connexion figée : tour ouvert sans aucun message du serveur. Google répond
/// à chaque `activityStart` en 10 ms (`voiceActivity`), bruit sans texte
/// compris (sonde du 2026-10-21) ; le tour repart sur une nouvelle connexion.
const STALL_TIMEOUT: Duration = Duration::from_secs(3);
/// Connexions figées de suite au bout desquelles Google est tenu pour muet
/// (une vingtaine de secondes, attentes comprises) : un relais peut prendre la
/// suite.
pub const MUTE_AFTER: u32 = 5;
/// Tour assez long pour que son texte absent soit signalé (3 s).
const NOTICED: usize = 3 * RATE;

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
    /// Texte d'un tour jamais venu : connexion à lâcher, un texte en retard
    /// serait pris pour celui du tour suivant.
    Abandon,
    /// Google va la fermer : connexion à quitter entre deux tours.
    Leave,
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
    /// Texte provisoire reçu depuis le dernier texte du tour : rendu avec
    /// lui si le texte n'arrive pas.
    interim: String,
    ended_at: Option<Instant>,
    /// `activityStart` envoyé à cet instant sur la connexion actuelle.
    opened_at: Option<Instant>,
    /// Un message du serveur est arrivé depuis.
    heard: bool,
    /// Un message du serveur est arrivé depuis `activityEnd`.
    heard_ended: bool,
    /// Déjà renvoyé parce que la connexion s'était tue après sa fin.
    resent: bool,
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
    /// Plus aucune connexion ne s'ouvre.
    unreachable: Outage,
    /// Des connexions s'ouvrent, et se coupent toutes pendant un tour, sans
    /// texte ni refus de Google (mandataire, antivirus).
    cut: Outage,
    /// Fermetures par Google d'affilée sans aucun texte entre elles.
    refusals: Refusals,
    /// Google a annoncé qu'il fermerait la connexion (`goAway`).
    leaving: bool,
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
            interim: String::new(),
            ended_at: None,
            opened_at: None,
            heard: false,
            heard_ended: false,
            resent: false,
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
        self.unreachable.over();
        self.pump(now)
    }

    /// Ouverture échouée à `now` : nouvel essai après l'attente rendue,
    /// `wait` au plus.
    pub(crate) fn connect_failed(&mut self, now: Instant, wait: Duration) -> Duration {
        self.connecting = false;
        self.unreachable.failed(now.into_std());
        let wait = self.unreachable.wait(now.into_std(), wait);
        self.retry_at = Some(now + wait);
        wait
    }

    /// Connexion coupée pendant un tour : renvoyé sur la prochaine, ouverte
    /// après `wait` au plus.
    pub(crate) fn cut(&mut self, now: Instant, wait: Duration) {
        self.cut.failed(now.into_std());
        self.lost(Some(now + self.cut.wait(now.into_std(), wait)));
    }

    /// Connexion perdue (ou fermée exprès) : le tour en cours chez Google
    /// sera renvoyé en entier sur la prochaine.
    pub(crate) fn lost(&mut self, retry_at: Option<Instant>) {
        self.leaving = false;
        self.connected = false;
        self.connecting = false;
        self.retry_at = retry_at;
        if let Some(front) = self.turns.front_mut()
            && front.phase != Phase::Waiting
        {
            front.phase = Phase::Waiting;
            // Le texte à l'écran reste en réserve : rendu si le tour
            // renvoyé ne donne plus rien.
            if !front.texts.is_empty() {
                let interim = std::mem::take(&mut front.interim);
                front.texts.push(interim);
                front.interim = join_all(&front.texts);
            }
            front.texts.clear();
            front.ended_at = None;
            front.opened_at = None;
            front.heard = false;
            front.heard_ended = false;
        }
    }

    /// `activityEnd` parti : le texte est attendu à partir de maintenant (un
    /// long tour renvoyé met du temps à passer).
    pub(crate) fn end_sent(&mut self, now: Instant) {
        if let Some(front) = self.turns.front_mut()
            && front.phase == Phase::Ended
        {
            front.ended_at = Some(now);
        }
    }

    /// Google va fermer la connexion : plus de tour dessus.
    pub(crate) fn go_away(&mut self, now: Instant) -> Vec<Action> {
        self.leaving = true;
        self.pump(now)
    }

    /// Aucune réponse sur [`MUTE_AFTER`] connexions de suite, ou plus une qui
    /// s'ouvre ou qui tienne ([`Outage`]).
    pub(crate) fn mute(&self) -> bool {
        self.stalls >= MUTE_AFTER || self.unreachable.lasting() || self.cut.lasting()
    }

    /// Message du serveur, quel qu'il soit : la connexion répond.
    pub(crate) fn heard(&mut self) {
        self.stalls = 0;
        if let Some(front) = self.turns.front_mut()
            && front.phase != Phase::Waiting
        {
            front.heard = true;
            front.heard_ended = front.phase == Phase::Ended;
        }
    }

    pub(crate) fn message(&mut self, item: Incoming, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(front) = self.turns.front_mut() else {
            return out;
        };
        // Il écrit encore : le délai repart.
        if front.phase == Phase::Ended && matches!(item, Incoming::Interim(_) | Incoming::Final(_))
        {
            front.ended_at = Some(now);
        }
        match item {
            Incoming::Interim(text) if front.phase != Phase::Waiting => {
                front.interim.clone_from(&text);
                out.push(Action::Emit(SttEvent::Partial { id: front.id, text }));
            }
            Incoming::Final(text) if front.phase != Phase::Waiting => {
                self.refusals.answered();
                self.cut.over();
                front.interim.clear();
                front.texts.push(text);
            }
            Incoming::Complete if front.phase == Phase::Ended => {
                self.refusals.answered();
                // Renvoyé et resté sans texte : celui de la connexion
                // d'avant, encore à l'écran, vaut mieux que rien.
                out.push(if front.texts.is_empty() {
                    self.finish_unanswered()
                } else {
                    self.finish()
                });
                out.extend(self.pump(now));
            }
            _ => {}
        }
        out
    }

    /// Google a fermé la connexion pendant le tour de tête (à appeler avant
    /// [`Self::lost`]) : le tour est renvoyé ou abandonné ; `None` : plus
    /// rien ne passe (voir [`Refusals`]).
    pub(crate) fn refused(&mut self) -> Option<Vec<Action>> {
        let verdict = self.refusals.refused();
        if verdict == Refused::GiveUp {
            return None;
        }
        let mut out = Vec::new();
        if verdict == Refused::DropPassage
            && let Some(front) = self.turns.front()
        {
            let lost = front.end.unwrap_or(self.fed).saturating_sub(front.start);
            out.push(self.finish_unanswered());
            out.push(Action::Emit(SttEvent::Notice(wording::speech_lost(
                lost as f64 / RATE as f64,
            ))));
        }
        Some(out)
    }

    /// Connexion figée : abandonnée, le tour repart sur une nouvelle. Texte
    /// d'un tour jamais venu (connexion qui répond) : le tour est clos avec ce
    /// qui est arrivé, sans être renvoyé, et la connexion lâchée.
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
        // Du texte à l'écran, puis plus un message depuis la fin du tour : la
        // connexion est morte, la suite de la phrase s'y est perdue. Renvoyé,
        // une fois.
        if late
            && let Some(front) = self.turns.front_mut()
            && !front.heard_ended
            && !front.resent
            && !front.interim.is_empty()
        {
            front.resent = true;
            self.lost(None);
            out.push(Action::Abandon);
            out.extend(self.pump(now));
            return out;
        }
        if late && let Some(front) = self.turns.front() {
            let nothing = front.texts.is_empty() && front.interim.is_empty();
            let length = front.end.map_or(0, |end| end.saturating_sub(front.start));
            out.push(self.finish_unanswered());
            // Un bruit bref n'a pas de texte non plus : rien à en dire.
            if nothing && length >= NOTICED {
                let seconds = length as f64 / RATE as f64;
                out.push(Action::Emit(SttEvent::Notice(wording::no_text(seconds))));
            }
            self.lost(None);
            out.push(Action::Abandon);
        }
        out.extend(self.pump(now));
        out
    }

    /// Arrêt : le tour ouvert finit là où le son s'arrête.
    pub(crate) fn close(&mut self, now: Instant) -> Vec<Action> {
        self.end(self.fed, now)
    }

    /// Plus rien n'arrivera : les tours qui ont du texte, même provisoire,
    /// sont rendus avec ; les autres sont oubliés.
    pub(crate) fn flush(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        while let Some(front) = self.turns.front() {
            if front.texts.is_empty() && front.interim.is_empty() {
                self.turns.pop_front();
            } else {
                out.push(self.finish_unanswered());
            }
        }
        out
    }

    /// Tour de tête clos sans la fin attendue de Google : le texte provisoire
    /// compte aussi.
    fn finish_unanswered(&mut self) -> Action {
        if let Some(front) = self.turns.front_mut()
            && !front.interim.is_empty()
        {
            let interim = std::mem::take(&mut front.interim);
            front.texts.push(interim);
        }
        self.finish()
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let final_due = self
            .turns
            .front()
            .filter(|t| t.phase == Phase::Ended)
            .and_then(|t| t.ended_at)
            .map(|e| e + FINAL_TIMEOUT);
        // Rien à envoyer : l'heure du prochain essai ne réveille personne (le
        // prochain tour la relira).
        let retry = self.retry_at.filter(|_| !self.turns.is_empty());
        [final_due, self.stall_due(), retry]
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
        self.cut.over();
        let seconds = |s: usize| s as f64 / RATE as f64;
        Action::Emit(SttEvent::Final {
            id: turn.id,
            text: dictation_text(&join_all(&turn.texts)),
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
            // Ce qui s'en lisait déjà reste.
            out.push(self.finish_unanswered());
        }
        if lost > 0 {
            out.push(Action::Emit(SttEvent::Notice(wording::speech_lost(
                lost as f64 / RATE as f64,
            ))));
        }
        out
    }

    /// Fait avancer le tour de tête : ouverture, audio, fermeture.
    fn pump(&mut self, now: Instant) -> Vec<Action> {
        let mut out = self.drop_soundless();
        if self.leaving && self.connected && self.between_turns() {
            self.lost(None);
            out.push(Action::Leave);
        }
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
    /// Arrêt : le tour en cours est fini, ses derniers textes attendus, puis
    /// le moteur s'arrête.
    Finish,
    Stop,
}

/// Transcription par tours dans son propre thread (runtime tokio).
pub struct GeminiTurns {
    tx: tmpsc::UnboundedSender<Cmd>,
    mute: Arc<AtomicBool>,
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
        let mute = Arc::new(AtomicBool::new(false));
        let told = mute.clone();
        let tx = live::spawn_worker("gemini-tours", events, notify, move |events, notify, rx| {
            Driver::new(api_key, config, events, notify, told).run(rx)
        })?;
        Ok(Self { tx, mute })
    }

    /// Google ne répond plus à aucune connexion, ou plus aucune ne s'ouvre ou
    /// ne tient depuis une minute ; les essais continuent, et ceci redevient
    /// faux à sa première réponse.
    pub fn mute(&self) -> bool {
        self.mute.load(Ordering::Relaxed)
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

    /// Arrêt : les derniers textes arrivent sur `events` (au plus 3 s,
    /// provisoire compris), qui se ferme ensuite. Garder le moteur jusque-là.
    pub fn finish(&self) {
        let _ = self.tx.send(Cmd::Finish);
    }
}

impl Drop for GeminiTurns {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
    }
}

struct Conn {
    ws: WsStream,
    opened: Instant,
}

/// Pilote réseau de la file : connexion, envois, réception.
struct Driver {
    /// Adresse du service ; les essais donnent la leur.
    url: String,
    key: String,
    setup: String,
    events: mpsc::Sender<SttEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
    turns: Turns,
    conn: Option<Conn>,
    connecting: Option<Connecting>,
    backoff: Backoff,
    /// Refus définitif de Google : plus aucune connexion.
    refused: bool,
    recent: VecDeque<f32>,
    recent_start: usize,
    idle_since: Instant,
    /// Arrêt demandé : les derniers textes sont attendus jusque-là.
    closing: Option<Instant>,
    /// Ce que [`GeminiTurns::mute`] rend.
    mute: Arc<AtomicBool>,
}

impl Driver {
    fn new(
        key: String,
        config: TranscribeConfig,
        events: mpsc::Sender<SttEvent>,
        notify: Arc<dyn Fn() + Send + Sync>,
        mute: Arc<AtomicBool>,
    ) -> Self {
        Self {
            mute,
            url: WS_ENDPOINT.to_owned(),
            key,
            // Même setup que la dictée : détection du serveur coupée.
            setup: setup_message(&config, Mode::Dictation),
            events,
            notify,
            turns: Turns::default(),
            conn: None,
            connecting: None,
            backoff: Backoff::default(),
            refused: false,
            recent: VecDeque::new(),
            recent_start: 0,
            idle_since: Instant::now(),
            closing: None,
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
                    Some(Cmd::Finish) => {
                        self.closing = Some(Instant::now() + FINAL_TIMEOUT);
                        self.turns.close(Instant::now())
                    }
                    Some(Cmd::Stop) | None => break,
                },
                result = poll_connecting(&mut self.connecting) => {
                    self.connecting = None;
                    self.on_connected(result)
                }
                message = next_message(self.conn.as_mut().map(|c| &mut c.ws)) => self.on_message(message),
                () = sleep_until(deadline) => self.on_deadline().await,
            };
            self.apply(actions).await;
            self.mute.store(self.turns.mute(), Ordering::Relaxed);
            if let Some(until) = self.closing
                && (self.turns.is_empty() || self.refused || Instant::now() >= until)
            {
                break;
            }
        }
        // Moteur lâché sans attendre compris : son relais écrit d'abord ce qui
        // était à l'écran.
        self.flush();
        // Événements fermés avant la connexion : qui les lit n'attend pas
        // ses adieux.
        let conn = self.conn.take();
        drop(self);
        if let Some(conn) = conn {
            live::close(conn.ws).await;
        }
    }

    /// Rend les tours en attente qui ont du texte.
    fn flush(&mut self) {
        for action in self.turns.flush() {
            if let Action::Emit(event) = action {
                self.emit(event);
            }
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
        deadlines.extend(self.closing);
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
        if rotate && let Some(conn) = self.conn.take() {
            // Entre deux tours : rien à renvoyer, la prochaine connexion
            // s'ouvrira avec le prochain tour.
            live::close(conn.ws).await;
            self.turns.lost(None);
        }
        self.turns.tick(now)
    }

    fn on_connected(&mut self, result: Result<WsStream, OpenError>) -> Vec<Action> {
        let now = Instant::now();
        match result {
            Ok(ws) => {
                self.conn = Some(Conn { ws, opened: now });
                self.turns.connected(now)
            }
            Err(e) if e.permanent => {
                // Refus définitif (clé invalide…) : échec, le relais prend la suite.
                self.refused = true;
                self.flush();
                self.emit(SttEvent::Failed(wording::gemini(&e)));
                self.turns.connect_failed(now, RETRY_MAX);
                Vec::new()
            }
            Err(e) => {
                let wait = self.turns.connect_failed(now, self.backoff.advance());
                self.emit(SttEvent::Notice(wording::retry_in(&e, wait)));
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
                let refusal = live::is_refusal(frame.as_ref());
                let reason =
                    wording::closed_by_google(frame.map(|f| format!("{} {}", f.code, f.reason)));
                return if refusal {
                    self.on_refused(reason)
                } else {
                    self.on_lost(reason)
                };
            }
            Some(Ok(_)) => return Vec::new(),
            Some(Err(reason)) => return self.on_lost(reason),
            None => return self.on_lost(wording::closed()),
        };
        let Ok(parsed) = ServerMessage::parse(&text) else {
            return Vec::new();
        };
        // Avant le texte : la fin du tour n'en ouvrira pas un autre ici.
        let mut out = if parsed.go_away.is_some() {
            self.turns.go_away(now)
        } else {
            Vec::new()
        };
        for item in incoming(&parsed) {
            // L'attente entre deux essais ne repart de zéro que sur un
            // résultat : une connexion ouverte peut se refermer aussitôt.
            if matches!(item, Incoming::Final(_) | Incoming::Complete) {
                self.backoff.reset();
            }
            out.extend(self.turns.message(item, now));
        }
        if self.turns.is_empty() {
            self.idle_since = now;
        }
        out
    }

    /// Fermeture par Google : un tour qui la provoque à chaque fois est
    /// abandonné, puis la transcription.
    fn on_refused(&mut self, reason: String) -> Vec<Action> {
        if self.turns.between_turns() {
            return self.on_lost(reason);
        }
        let Some(mut actions) = self.turns.refused() else {
            self.conn = None;
            self.refused = true;
            self.turns.lost(None);
            self.flush();
            self.emit(SttEvent::Failed(wording::connection_lost(&reason)));
            return Vec::new();
        };
        actions.extend(self.on_lost(reason));
        actions
    }

    /// Connexion perdue : un tour en cours est renvoyé sur la suivante ;
    /// sans tour, elle ne se rouvre qu'au prochain.
    fn on_lost(&mut self, reason: String) -> Vec<Action> {
        self.conn = None;
        if self.turns.between_turns() {
            self.turns.lost(None);
            return self.turns.tick(Instant::now());
        }
        self.emit(SttEvent::Notice(wording::connection_lost_reconnecting(
            &reason,
        )));
        self.turns.cut(Instant::now(), self.backoff.advance());
        Vec::new()
    }

    async fn apply(&mut self, actions: Vec<Action>) {
        for action in actions {
            let ok = match action {
                Action::Connect => {
                    if self.connecting.is_none() && !self.refused {
                        let setup = self.setup.clone();
                        self.connecting = Some(live::opening(&self.url, &self.key, setup));
                    }
                    true
                }
                Action::Start => self.send(activity_message(true)).await,
                Action::End => {
                    let sent = self.send(activity_message(false)).await;
                    if sent {
                        self.turns.end_sent(Instant::now());
                    }
                    sent
                }
                Action::Audio(range) => self.send_audio(range).await,
                Action::Emit(event) => {
                    self.emit(event);
                    true
                }
                Action::Stalled { wait } => {
                    // Lâchée sans fermeture propre (qui pourrait bloquer).
                    self.conn = None;
                    self.emit(SttEvent::Notice(wording::stalled_turn(STALL_TIMEOUT, wait)));
                    true
                }
                Action::Abandon => {
                    self.conn = None;
                    true
                }
                Action::Leave => {
                    if let Some(conn) = self.conn.take() {
                        live::close(conn.ws).await;
                    }
                    true
                }
            };
            if !ok {
                // Connexion perdue pendant l'envoi : la file reprend le tour.
                let next = self.on_lost(wording::lost_while_sending());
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
        live::send(&mut conn.ws, text).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::fake_server::{FakeConn, FakeServer, received};
    use crate::reconnect::UNREACHABLE_AFTER;

    fn s(seconds: f64) -> usize {
        (seconds * RATE as f64) as usize
    }

    /// Google ferme à chaque fois sur ce tour : abandonné à la troisième ;
    /// au sixième refus sans aucun texte, la transcription renonce.
    #[test]
    fn turns_google_keeps_closing_on_are_dropped_then_it_gives_up() {
        let t0 = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, t0);
        t.audio(s(1.0), t0);
        t.end(s(1.0), t0);
        for _ in 0..2 {
            assert_eq!(t.refused(), Some(vec![]));
            t.lost(None);
            t.connected(t0);
        }
        let out = t.refused().expect("tour abandonné, pas la transcription");
        assert!(
            matches!(out[0], Action::Emit(SttEvent::Final { id: 0, .. })),
            "{out:?}"
        );
        assert!(
            matches!(out[1], Action::Emit(SttEvent::Notice(_))),
            "{out:?}"
        );
        t.lost(None);
        t.start(s(2.0), t0);
        t.audio(s(2.0), t0);
        t.connected(t0);
        for _ in 0..2 {
            assert_eq!(t.refused(), Some(vec![]));
            t.lost(None);
            t.connected(t0);
        }
        assert_eq!(t.refused(), None);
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
        u.connect_failed(now, Duration::from_secs(2));
        assert!(u.audio(10, now + Duration::from_secs(1)).is_empty());
        assert_eq!(u.tick(now + Duration::from_secs(2)), vec![Action::Connect]);
    }

    /// Texte d'un tour jamais venu : sa connexion ne ressert pas, un texte en
    /// retard y serait pris pour celui du tour suivant.
    #[test]
    fn a_turn_left_without_text_takes_its_connection_with_it() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.heard();
        t.audio(s(5.0), now);
        t.end(s(5.0), now);
        // Envoi long : le délai court à partir de son départ.
        let sent = now + Duration::from_secs(4);
        t.end_sent(sent);
        assert!(t.tick(now + FINAL_TIMEOUT).is_empty());
        let out = t.tick(sent + FINAL_TIMEOUT);
        assert!(
            matches!(
                &out[..],
                [
                    Action::Emit(SttEvent::Final { id: 0, .. }),
                    Action::Emit(SttEvent::Notice(_)),
                    Action::Abandon
                ]
            ),
            "{out:?}"
        );
        assert_eq!(t.start(s(6.0), sent), vec![Action::Connect]);
    }

    /// `goAway` : le tour en cours finit, le suivant part sur une autre
    /// connexion.
    #[test]
    fn a_connection_google_will_close_is_left_between_turns() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        t.end(s(1.0), now);
        assert!(t.go_away(now).is_empty(), "le texte est attendu");
        t.start(s(2.0), now);
        let out = t.message(Incoming::Complete, now);
        assert!(
            matches!(
                &out[..],
                [
                    Action::Emit(SttEvent::Final { id: 0, .. }),
                    Action::Leave,
                    Action::Connect
                ]
            ),
            "{out:?}"
        );
        assert_eq!(t.connected(now)[0], Action::Start);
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
        let away = Duration::from_secs(120);
        let back = now + away;
        t.connect_failed(now, away);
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
                    && m == "Gemini\u{a0}: 5 s de parole perdues (coupure trop longue)"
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
        assert!(t.mute());
        // Google répond de nouveau : la série repart de zéro.
        t.connected(at);
        t.heard();
        assert!(!t.mute());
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

    /// Arrêt pendant qu'on parle : le texte provisoire devient la phrase, une
    /// seule fois ; un tour sans texte disparaît.
    #[test]
    fn stopping_keeps_what_was_being_said() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        t.message(Incoming::Final("Bonjour.".into()), now);
        t.message(Incoming::Interim("ça va".into()), now);
        assert_eq!(t.close(now), vec![Action::End]);
        let out = t.flush();
        assert!(
            matches!(&out[..], [Action::Emit(SttEvent::Final { id: 0, text, end: Some(e), .. })]
                if text.contains("Bonjour.") && text.contains("ça va") && *e == 1.0),
            "{out:?}"
        );
        assert!(t.flush().is_empty() && t.is_empty());
        t.start(s(2.0), now);
        assert!(t.flush().is_empty() && t.is_empty());
    }

    /// Texte jamais venu après la fin du tour : le provisoire reste.
    #[test]
    fn a_turn_without_its_text_keeps_the_interim() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        t.end(s(1.0), now);
        t.heard();
        t.message(Incoming::Interim("bonsoir".into()), now);
        let out = t.tick(now + FINAL_TIMEOUT);
        assert!(
            matches!(&out[..], [Action::Emit(SttEvent::Final { text, .. }), ..] if text.contains("onsoir")),
            "{out:?}"
        );
    }

    /// Connexion perdue pendant un tour : ce qui était à l'écran sort encore
    /// si Google ne répond plus jamais, et un nouveau texte le remplace.
    #[test]
    fn text_on_screen_survives_a_lost_connection() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        t.message(Incoming::Final("Bonjour.".into()), now);
        t.message(Incoming::Interim("ça va".into()), now);
        t.lost(None);
        t.lost(None);
        let out = t.flush();
        assert!(
            matches!(&out[..], [Action::Emit(SttEvent::Final { text, .. })]
                if text.matches("Bonjour.").count() == 1 && text.contains("ça va")),
            "{out:?}"
        );
        connect_again(&mut t, now);
        t.message(Incoming::Interim("ancien".into()), now);
        t.lost(None);
        t.connected(now);
        t.message(Incoming::Final("Nouveau.".into()), now);
        let out = t.flush();
        assert!(
            matches!(&out[..], [Action::Emit(SttEvent::Final { text, .. })]
                if text == "Nouveau."),
            "{out:?}"
        );
    }

    /// Réseau coupé : muet à l'essai qui échoue au bout d'une minute, pas
    /// avant (le réseau revenu entre-temps, cet essai aurait réussi).
    #[test]
    fn a_network_down_for_a_minute_is_told_to_the_relay() {
        let now = Instant::now();
        let mut t = Turns::default();
        t.start(0, now);
        t.audio(s(1.0), now);
        let mut backoff = Backoff::default();
        let mut at = now;
        for wait in [1, 2, 4, 8, 16, 29] {
            let wait = Duration::from_secs(wait);
            assert_eq!(t.connect_failed(at, backoff.advance()), wait);
            assert!(!t.mute());
            at += wait;
            assert_eq!(t.next_deadline(), Some(at));
            assert_eq!(t.tick(at), vec![Action::Connect]);
        }
        assert_eq!(at, now + UNREACHABLE_AFTER);
        assert!(!t.mute());
        assert_eq!(t.connect_failed(at, backoff.advance()), RETRY_MAX);
        assert!(t.mute());
        t.connected(at);
        assert!(!t.mute());
    }

    /// Connexions qui s'ouvrent, répondent au début du tour, puis se coupent
    /// sans refus : muet au bout d'une minute ; un texte entre deux repart de
    /// zéro.
    #[test]
    fn connections_always_cut_during_a_turn_are_told_to_the_relay() {
        let now = Instant::now();
        let cuts = |t: &mut Turns, mut at: Instant| {
            let end = at + UNREACHABLE_AFTER;
            while at < end {
                assert!(!t.mute());
                t.heard();
                t.cut(at, Duration::from_secs(25));
                at = t.next_deadline().expect("nouvel essai");
                assert_eq!(t.tick(at), vec![Action::Connect]);
                assert_eq!(t.connected(at)[0], Action::Start);
            }
            t.heard();
            at
        };
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        let at = cuts(&mut t, now);
        t.message(Incoming::Final("Bonjour.".into()), at);
        t.cut(at, Duration::ZERO);
        t.tick(at);
        t.connected(at);
        assert!(!t.mute());
        let at = cuts(&mut t, at);
        t.cut(at, Duration::ZERO);
        assert!(t.mute());
    }

    /// Moteur lâché (le relais prend la suite) : la phrase à l'écran est
    /// rendue, puis les événements se ferment.
    #[test]
    fn an_engine_let_go_gives_what_was_on_screen() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (events, rx) = mpsc::channel();
        let config = TranscribeConfig {
            model: "modele".into(),
            languages: Vec::new(),
            smart: false,
            vocabulary: Vec::new(),
        };
        let mut driver = Driver::new(
            "cle".into(),
            config,
            events,
            Arc::new(|| {}),
            Arc::default(),
        );
        let now = Instant::now();
        connect(&mut driver.turns, now);
        driver.turns.audio(s(1.0), now);
        driver
            .turns
            .message(Incoming::Interim("Bonjour à tous".into()), now);
        driver.turns.cut(now, RETRY_MAX);
        let (tx, commands) = tmpsc::unbounded_channel();
        tx.send(Cmd::Stop).unwrap();
        runtime.block_on(driver.run(commands));
        let given: Vec<SttEvent> = rx.iter().collect();
        assert!(
            matches!(&given[..], [SttEvent::Final { id: 0, text, .. }] if text.contains("Bonjour")),
            "{given:?}"
        );
    }

    /// Réseau coupé, puis plus personne ne parle : le tour trop vieux est clos
    /// et plus rien ne réveille le moteur (l'heure de l'essai, passée, le
    /// faisait tourner sans fin).
    #[test]
    fn nothing_wakes_the_engine_once_the_queue_is_empty() {
        let now = Instant::now();
        for failed_after in [false, true] {
            let mut t = Turns::default();
            t.start(0, now);
            t.audio(s(2.0), now);
            t.end(s(2.0), now);
            if !failed_after {
                t.connect_failed(now, RETRY_MAX);
            }
            t.audio(s(100.0), now);
            assert!(t.is_empty());
            if failed_after {
                t.connect_failed(now, RETRY_MAX);
            }
            assert_eq!(t.next_deadline(), None);
            // Le prochain tour attend quand même l'heure prévue.
            assert!(t.start(s(102.0), now).is_empty());
            assert_eq!(t.next_deadline(), Some(now + RETRY_MAX));
        }
    }

    /// Texte à l'écran, puis coupure : renvoyé, le tour finit sans texte, ou
    /// son audio n'est plus gardé. Ce qui se lisait reste.
    #[test]
    fn text_on_screen_is_not_erased_by_an_empty_answer() {
        let now = Instant::now();
        let seen = |out: &[Action]| {
            out.iter().any(
                |a| matches!(a, Action::Emit(SttEvent::Final { text, .. }) if text == "bonjour"),
            )
        };
        let spoken = || {
            let mut t = Turns::default();
            connect(&mut t, now);
            t.audio(s(1.0), now);
            t.message(Incoming::Interim("bonjour".into()), now);
            t.end(s(1.0), now);
            t.lost(Some(now + RETRY_MAX));
            t
        };
        let mut t = spoken();
        t.connected(now);
        assert!(seen(&t.message(Incoming::Complete, now)));
        let mut t = spoken();
        assert!(seen(&t.audio(s(95.0), now)));
    }

    /// La connexion meurt après le début du texte : le tour est renvoyé, une
    /// seule fois.
    #[test]
    fn a_turn_whose_connection_died_is_sent_once_more() {
        let now = Instant::now();
        let mut t = Turns::default();
        connect(&mut t, now);
        t.audio(s(1.0), now);
        t.heard();
        t.message(Incoming::Interim("bon".into()), now);
        t.end(s(1.0), now);
        let at = now + FINAL_TIMEOUT;
        assert_eq!(t.tick(at), vec![Action::Abandon, Action::Connect]);
        assert_eq!(t.connected(at)[0], Action::Start);
        t.heard();
        t.message(Incoming::Interim("bonj".into()), at);
        let out = t.tick(at + FINAL_TIMEOUT);
        assert!(
            matches!(&out[..], [Action::Emit(SttEvent::Final { text, .. }), Action::Abandon]
                if text == "bonj"),
            "{out:?}"
        );
    }

    fn connect_again(t: &mut Turns, now: Instant) {
        t.start(s(2.0), now);
        t.audio(s(2.0), now);
        t.connected(now);
    }

    /// Rien en attente : l'arrêt ne fait pas patienter.
    #[test]
    fn finishing_an_idle_engine_is_immediate() {
        let (events, received) = mpsc::channel();
        let config = TranscribeConfig {
            model: "modele".into(),
            languages: Vec::new(),
            smart: false,
            vocabulary: Vec::new(),
        };
        let turns =
            GeminiTurns::spawn("cle".into(), config, events, Arc::new(|| {})).expect("moteur");
        assert!(!turns.mute());
        turns.finish();
        assert_eq!(
            received.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    /// Un pilote branché sur le faux service.
    fn driver_on(server: &FakeServer) -> (Driver, mpsc::Receiver<SttEvent>) {
        let (events, received) = mpsc::channel();
        let config = TranscribeConfig {
            model: "modele".into(),
            languages: Vec::new(),
            smart: false,
            vocabulary: Vec::new(),
        };
        let (key, mute) = ("cle-de-test".to_owned(), Arc::default());
        let mut driver = Driver::new(key, config, events, Arc::new(|| {}), mute);
        driver.url = server.url.clone();
        (driver, received)
    }

    /// Un tour de `seconds`, un niveau par dixième, envoyé d'un coup.
    fn speak(orders: &tmpsc::UnboundedSender<Cmd>, at: usize, tenths: usize) {
        let sound = (1..=tenths).flat_map(|i| vec![i as f32 / 100.0; RATE / 10]);
        orders.send(Cmd::Start(at)).unwrap();
        orders.send(Cmd::Audio(sound.collect())).unwrap();
        orders.send(Cmd::End(at + tenths * RATE / 10)).unwrap();
    }

    fn whole(sound: &[f32], tenths: usize) -> bool {
        sound.len() == tenths * RATE / 10
            && (0..tenths).all(|i| {
                let heard = sound[i * RATE / 10];
                (heard - (i + 1) as f32 / 100.0).abs() < 1e-3
            })
    }

    async fn answer(conn: &mut FakeConn, text: &str) {
        let content = json!({"inputTranscription": {"text": text}, "generationComplete": true});
        conn.say(json!({"serverContent": content})).await;
    }

    /// Un tour coupé en route repart entier sur la connexion suivante ; son
    /// texte garde ses bornes, et la fin ferme la connexion.
    #[tokio::test]
    async fn a_turn_cut_on_the_way_is_sent_again_whole() {
        let server = FakeServer::start().await;
        let (driver, events) = driver_on(&server);
        let (orders, rx) = tmpsc::unbounded_channel();
        let running = tokio::spawn(driver.run(rx));
        // Après un long silence : le début du flux n'est plus gardé.
        orders.send(Cmd::Audio(vec![0.0; KEEP])).unwrap();
        speak(&orders, KEEP, 5);
        let mut first = server.open().await;
        assert!(whole(&first.turn().await, 5));
        drop(first);
        assert!(matches!(received(&events).await, SttEvent::Notice(_)));
        let mut second = server.open().await;
        assert!(whole(&second.turn().await, 5));
        answer(&mut second, "Bonjour.").await;
        let written = received(&events).await;
        assert!(
            matches!(&written, SttEvent::Final { id: 0, text, start: Some(s), end: Some(e), .. }
                if text == "Bonjour."
                    && *s == KEEP_SECONDS as f64
                    && *e == KEEP_SECONDS as f64 + 0.5),
            "{written:?}"
        );
        // Le tour suivant passe par la même connexion.
        speak(&orders, KEEP + s(0.5), 2);
        assert!(whole(&second.turn().await, 2));
        orders.send(Cmd::Finish).unwrap();
        answer(&mut second, "La suite.").await;
        let written = received(&events).await;
        assert!(matches!(written, SttEvent::Final { id: 1, .. }));
        assert!(second.next().await.is_none(), "connexion laissée ouverte");
        running.await.unwrap();
    }

    /// Google ne répond rien à un tour : dit une fois, et le tour repart.
    #[tokio::test]
    async fn an_unanswered_turn_is_sent_again() {
        let server = FakeServer::start().await;
        let (driver, events) = driver_on(&server);
        let (orders, rx) = tmpsc::unbounded_channel();
        let running = tokio::spawn(driver.run(rx));
        speak(&orders, 0, 3);
        let mut mute = server.open().await;
        assert!(whole(&mute.turn().await, 3));
        let mut second = server.open().await;
        assert!(whole(&second.turn().await, 3));
        answer(&mut second, "Bonjour.").await;
        assert!(matches!(received(&events).await, SttEvent::Notice(_)));
        let written = received(&events).await;
        assert!(
            matches!(written, SttEvent::Final { id: 0, .. }),
            "{written:?}"
        );
        orders.send(Cmd::Stop).unwrap();
        running.await.unwrap();
    }

    /// Google muet sur deux connexions de suite : la troisième attend.
    #[tokio::test]
    async fn a_connection_stalled_again_is_not_reopened_at_once() {
        let server = FakeServer::start().await;
        let (mut driver, events) = driver_on(&server);
        let mut now = Instant::now();
        connect(&mut driver.turns, now);
        now += STALL_TIMEOUT;
        let reopened = driver.turns.tick(now);
        driver.apply(reopened).await;
        assert!(driver.connecting.take().is_some());
        driver.turns.connected(now);
        now += STALL_TIMEOUT;
        let waiting = driver.turns.tick(now);
        driver.apply(waiting).await;
        assert!(driver.connecting.is_none(), "rouverte sans attendre");
        assert_eq!(events.try_iter().count(), 2);
    }

    /// Une connexion qui ne sert plus est rendue ; pas avant, ni en plein tour.
    #[tokio::test]
    async fn an_idle_connection_is_closed() {
        let server = FakeServer::start().await;
        let (mut driver, _events) = driver_on(&server);
        let long_ago = Instant::now().checked_sub(IDLE_CLOSE).expect("démarrage");
        for (idle_since, speaking, kept) in [
            (Instant::now(), false, true),
            (long_ago, true, true),
            (long_ago, false, false),
        ] {
            let opening = live::opening(&server.url, "cle-de-test", driver.setup.clone());
            let (ws, _conn) = tokio::join!(opening, server.open());
            driver.conn = Some(Conn {
                ws: ws.unwrap(),
                opened: Instant::now(),
            });
            driver.idle_since = idle_since;
            driver.turns = Turns::default();
            if speaking {
                connect(&mut driver.turns, Instant::now());
            }
            driver.on_deadline().await;
            assert_eq!(driver.conn.is_some(), kept, "en plein tour : {speaking}");
        }
        assert!(!driver.send(String::new()).await, "envoyé à personne");
    }
}
