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
use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc as tmpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use voxbridge_core::i18n::tr;
use voxbridge_core::stt::{STT_RATE, SttEvent, dictation_text};
use voxbridge_core::text::{join, join_all};

use crate::protocol::WS_ENDPOINT;

use crate::live::{
    self, BLOCK, Backoff, Connecting, FINAL_TIMEOUT, IDLE_CLOSE, Incoming, KEEP_SECONDS,
    OPEN_TIMEOUT, OpenError, ROTATE_AFTER, Refusals, Refused, incoming, message_text, next_message,
    poll_connecting, sleep_until,
};
use crate::protocol::{self, ServerMessage};
use crate::session::WsStream;
use crate::wording;

/// Sous-titres : nouvelle session à la première fin d'énoncé passé
/// [`ROTATE_AFTER`], d'office passé ce second délai (limite de 10 min par
/// session). 1 min 40 entre les deux : un énoncé de 40 s finit avant (vérifié
/// sur 10 min de lecture).
const ROTATE_FORCE: Duration = Duration::from_secs(9 * 60 + 40);
/// Dictée : appui sans son audible (crête sous −50 dBFS) : texte vide tout
/// de suite (Gemini ne répond rien à du silence, vérifié).
const SILENT_PEAK: f32 = 0.003;
/// Dictée : attente la plus longue après le relâchement, tant que Google écrit
/// encore ; moins que celle de l'appli (15 s).
const STILL_WRITING: Duration = Duration::from_secs(10);
/// Dictée : passé ce délai après le relâchement, l'appui ne repart plus : la
/// connexion (4 s) et le texte (3 s) viendraient après l'attente de l'appli.
const LAST_RESEND: Duration = Duration::from_millis(7_500);
/// Dictée : attente avant de rouvrir une connexion qui n'a pas abouti (réseau
/// pas encore revenu).
const REOPEN_AFTER: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscribeConfig {
    /// Modèle, sans le préfixe `models/`.
    pub model: String,
    /// Codes BCP-47 (« fr-FR ») ; vide : détection automatique de la langue.
    pub languages: Vec<String>,
    /// Mode SMART (mise en forme, hésitations retirées) ; sinon VERBATIM.
    pub smart: bool,
    /// Noms et termes à reconnaître (vide : rien n'est ajouté au message).
    pub vocabulary: Vec<String>,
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
    if !config.vocabulary.is_empty() {
        setup["inputAudioTranscription"]["customVocabulary"] = json!(config.vocabulary);
    }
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
    /// Sous-titres, arrêt : ce qui est à l'écran est rendu, puis le moteur
    /// s'arrête.
    Finish,
    Stop,
    /// Dictée : nouvelle liste de mots.
    Vocabulary(Vec<String>),
    Session {
        languages: Vec<String>,
        smart: bool,
    },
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
        let tx = live::spawn_worker("gemini-stt", events, notify, move |events, notify, rx| {
            Worker::new(api_key, config, mode, events, notify).run(rx)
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
    /// [`SttEvent::Failed`] s'il ne vient pas : 15 s au plus, l'appui reparti
    /// une fois compris.
    pub fn end(&self) {
        let _ = self.tx.send(Cmd::End);
    }

    /// Dictée : la liste de mots a changé, pour le prochain appui.
    pub fn set_vocabulary(&self, words: Vec<String>) {
        let _ = self.tx.send(Cmd::Vocabulary(words));
    }

    /// Langues et mise en forme de la dictée, à dire avant [`Self::begin`] :
    /// un changement ouvre une nouvelle connexion.
    pub fn set_session(&self, languages: Vec<String>, smart: bool) {
        let _ = self.tx.send(Cmd::Session { languages, smart });
    }

    /// Sous-titres, arrêt : le texte à l'écran arrive en phrase finie, puis
    /// les événements se ferment. Garder le moteur jusque-là.
    pub fn finish(&self) {
        let _ = self.tx.send(Cmd::Finish);
    }
}

impl Drop for GeminiStt {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
    }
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
    /// Échantillon du flux où il commence.
    from: usize,
    /// `activityStart` envoyé sur la connexion actuelle.
    started: bool,
    /// Google y a répondu, même sans texte.
    heard: bool,
    /// Relâché ; `activityEnd` envoyé ou à envoyer.
    released: Option<Instant>,
    end_sent: bool,
    /// Déjà recommencé sur une autre connexion.
    resent: bool,
    texts: Vec<String>,
    deadline: Option<Instant>,
    /// Crête de l'audio de l'appui.
    peak: f32,
}

impl Utterance {
    fn new(id: u64, from: usize) -> Self {
        Self {
            id,
            from,
            started: false,
            heard: false,
            released: None,
            end_sent: false,
            resent: false,
            texts: Vec::new(),
            deadline: None,
            peak: 0.0,
        }
    }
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
    backoff: Backoff,
    /// Sous-titres : fermetures par Google d'affilée sans aucun texte.
    refusals: Refusals,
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
    /// Texte provisoire reçu depuis le dernier texte : rendu à l'arrêt.
    seg_interim: String,
    /// Fin d'énoncé reçue avant son texte.
    seg_end: Option<f64>,
    /// Échantillon du flux où commence l'énoncé en cours (renvoyé après une
    /// rotation ou une coupure).
    resume_from: usize,
    rotate: bool,
    /// Adresse du service (les essais en donnent une autre).
    url: String,
    // Dictée.
    utterance: Option<Utterance>,
    /// La liste de mots a changé : la connexion ouverte a l'ancienne.
    stale: bool,
    /// Liste retirée le temps d'un second essai (vide sinon).
    dropped: Vec<String>,
    /// Liste que Gemini a refusée avec ce modèle : elle ne repart plus.
    refused_words: Vec<String>,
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
            backoff: Backoff::default(),
            refusals: Refusals::default(),
            refused: false,
            fed: 0,
            recent: VecDeque::new(),
            recent_start: 0,
            sent: 0,
            seg: 0,
            seg_start: None,
            seg_text: String::new(),
            seg_interim: String::new(),
            seg_end: None,
            resume_from: 0,
            rotate: false,
            url: WS_ENDPOINT.to_owned(),
            utterance: None,
            stale: false,
            dropped: Vec::new(),
            refused_words: Vec::new(),
            next_id: 0,
            idle_since: Instant::now(),
        }
    }

    fn emit(&self, event: SttEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }

    fn connect(&mut self) {
        self.retry_at = None;
        if self.connecting.is_none() && !self.refused {
            let setup = setup_message(&self.config, self.mode);
            self.connecting = Some(live::opening(&self.url, &self.key, setup));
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
                    Some(Cmd::Vocabulary(words)) => self.on_vocabulary(words),
                    Some(Cmd::Session { languages, smart }) => self.on_session(languages, smart),
                    Some(Cmd::Finish) => {
                        self.flush();
                        break;
                    }
                    Some(Cmd::Stop) | None => break,
                },
                result = poll_connecting(&mut self.connecting) => {
                    self.connecting = None;
                    self.on_connected(result).await;
                }
                message = next_message(self.conn.as_mut().map(|c| &mut c.ws)) => self.on_message(message).await,
                () = sleep_until(deadline) => self.on_deadline().await,
            }
        }
        // Événements fermés avant la connexion : qui les lit n'attend pas
        // ses adieux.
        let conn = self.conn.take();
        drop(self);
        if let Some(conn) = conn {
            live::close(conn.ws).await;
        }
    }

    /// Ferme la connexion, s'il y en a une.
    async fn hang_up(&mut self) {
        if let Some(conn) = self.conn.take() {
            live::close(conn.ws).await;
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
        if self.mode == Mode::Dictation
            && self.utterance.as_ref().is_none_or(|u| u.released.is_some())
        {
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
        match live::send(&mut conn.ws, text).await {
            Ok(()) => true,
            Err(reason) => {
                self.lost(reason).await;
                false
            }
        }
    }

    async fn on_begin(&mut self) {
        if self.mode != Mode::Dictation {
            return;
        }
        // Appui d'avant encore sans réponse : son texte en retard serait pris
        // pour celui-ci.
        if std::mem::take(&mut self.stale) || self.utterance.is_some() {
            self.connecting = None;
            self.hang_up().await;
        }
        self.next_id += 1;
        // Audio de cet appui seulement : l'ancien n'est jamais renvoyé.
        self.recent.clear();
        self.recent_start = self.fed;
        self.sent = self.fed;
        self.utterance = Some(Utterance::new(self.next_id, self.fed));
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
            let released = u.released.is_some();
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
        if u.released.is_some() {
            return;
        }
        u.released = Some(Instant::now());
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
                self.rotate = false;
                self.idle_since = Instant::now();
                match self.mode {
                    Mode::Subtitles => self.flush_audio(false).await,
                    Mode::Dictation if self.utterance.is_some() => self.start_activity().await,
                    Mode::Dictation => {}
                }
            }
            Err(e) => {
                if e.permanent && self.retry_without_words() {
                    return;
                }
                // Refusé sans la liste aussi : elle n'y était pour rien.
                self.keep_words();
                if self.mode == Mode::Dictation {
                    if !e.permanent && self.restart() {
                        self.retry_at = Some(Instant::now() + REOPEN_AFTER);
                    } else if self.utterance.take().is_some() {
                        self.emit(SttEvent::Failed(wording::gemini(&e)));
                    }
                } else if e.permanent {
                    // Refus définitif (clé invalide…) : échec, le relais prend la suite.
                    self.refused = true;
                    self.flush();
                    self.emit(SttEvent::Failed(wording::gemini(&e)));
                } else {
                    let wait = self.backoff.advance();
                    self.emit(SttEvent::Notice(wording::retry_in(&e, wait)));
                    self.retry_at = Some(Instant::now() + wait);
                }
            }
        }
    }

    async fn on_message(&mut self, message: Option<Result<Message, String>>) {
        let text = match message {
            Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => message_text(&message),
            Some(Ok(Message::Close(frame))) => {
                // Un refus peut n'arriver qu'au premier son (comme pour une
                // langue) : avant tout texte, on recommence sans les mots. Avec
                // le même réglage, il serait refusé encore.
                let invalid = frame.as_ref().is_some_and(|f| u16::from(f.code) == 1007);
                if invalid && self.retry_without_words() {
                    return;
                }
                let refusal = self.mode == Mode::Subtitles && live::is_refusal(frame.as_ref());
                let reason =
                    wording::closed_by_google(frame.map(|f| format!("{} {}", f.code, f.reason)));
                if invalid && self.mode == Mode::Dictation {
                    self.failed(&reason);
                    return;
                }
                if refusal && !self.on_refused(&reason) {
                    return;
                }
                self.lost(reason).await;
                return;
            }
            Some(Ok(_)) => return,
            Some(Err(reason)) => {
                self.lost(reason).await;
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
        if let Some(u) = &mut self.utterance {
            u.heard = u.started;
        }
        // Google va fermer la connexion : la quitter entre deux phrases.
        if parsed.go_away.is_some() {
            self.rotate = true;
        }
        for item in incoming(&parsed) {
            match self.mode {
                Mode::Subtitles => self.subtitle_item(item).await,
                Mode::Dictation => self.dictation_item(item),
            }
        }
        if self.rotate && self.conn.is_some() && self.between_sentences() {
            match self.mode {
                Mode::Subtitles => self.rotate_session().await,
                // La prochaine s'ouvrira au prochain appui.
                Mode::Dictation => {
                    self.rotate = false;
                    self.hang_up().await;
                }
            }
        }
    }

    /// Aucune phrase ni aucun appui en cours.
    fn between_sentences(&self) -> bool {
        match self.mode {
            Mode::Subtitles => {
                self.seg_start.is_none() && self.seg_text.is_empty() && self.seg_interim.is_empty()
            }
            Mode::Dictation => self.utterance.is_none(),
        }
    }

    async fn subtitle_item(&mut self, item: Incoming) {
        let base = self.conn.as_ref().map_or(0.0, |c| c.base);
        match item {
            Incoming::Interim(text) => {
                self.seg_interim.clone_from(&text);
                self.emit(SttEvent::Partial { id: self.seg, text });
            }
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
                // L'attente entre deux essais ne repart de zéro que sur un
                // résultat : une connexion ouverte peut se refermer aussitôt.
                self.backoff.reset();
                self.refusals.answered();
                self.seg_interim.clear();
                self.seg_text = join(&self.seg_text, &text);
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

    /// Plus rien n'arrivera : ce qui est à l'écran devient la phrase.
    fn flush(&mut self) {
        let interim = std::mem::take(&mut self.seg_interim);
        if !interim.is_empty() {
            self.seg_text = join(&self.seg_text, &interim);
        }
        if !self.seg_text.is_empty() {
            self.finish_segment(None);
        }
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
        self.seg_interim.clear();
    }

    /// Nouvelle session : l'audio depuis le début de l'énoncé en cours (ou
    /// la dernière fin d'énoncé) y est renvoyé, rien n'est perdu.
    async fn rotate_session(&mut self) {
        self.rotate = false;
        self.hang_up().await;
        self.sent = self.resume_from.max(self.recent_start);
        self.emit(SttEvent::Notice(
            tr!("gemini_stt.gemini_new_session_10_min_limit").into(),
        ));
        self.connect();
    }

    /// Le second essai n'a pas abouti : la liste retirée revient.
    fn keep_words(&mut self) {
        if !self.dropped.is_empty() {
            self.config.vocabulary = std::mem::take(&mut self.dropped);
        }
    }

    fn dictation_item(&mut self, item: Incoming) {
        // Du texte sans la liste, après un refus avec elle : c'était elle.
        if matches!(item, Incoming::Interim(_) | Incoming::Final(_)) && !self.dropped.is_empty() {
            self.refused_words = std::mem::take(&mut self.dropped);
            self.emit(SttEvent::Notice(wording::words_refused()));
        }
        let Some(u) = &mut self.utterance else {
            return;
        };
        let id = u.id;
        // Il écrit encore : le délai repart, sans dépasser ce que l'appli
        // attend.
        if matches!(item, Incoming::Interim(_) | Incoming::Final(_))
            && let (Some(released), Some(deadline)) = (u.released, u.deadline)
        {
            let later = (Instant::now() + FINAL_TIMEOUT).min(released + STILL_WRITING);
            u.deadline = Some(deadline.max(later));
        }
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
                text: dictation_text(&join_all(&u.texts)),
                start: None,
                end: None,
                provisional: false,
            });
        }
    }

    async fn on_deadline(&mut self) {
        let now = Instant::now();
        if self
            .utterance
            .as_ref()
            .is_some_and(|u| u.deadline.is_some_and(|d| d <= now))
        {
            // Rien du tout depuis le début de l'appui : connexion morte sans
            // le dire.
            let dead = self
                .utterance
                .as_ref()
                .is_some_and(|u| u.end_sent && !u.heard);
            if dead && self.resend() {
                return;
            }
            // Un texte en retard serait pris pour celui de l'appui suivant :
            // la connexion ne resservira pas.
            self.hang_up().await;
            if self.utterance.as_ref().is_some_and(|u| u.texts.is_empty()) {
                self.utterance = None;
                self.emit(SttEvent::Failed(
                    tr!("gemini_stt.text_not_received_in_time").into(),
                ));
            } else {
                self.finish_utterance();
            }
            return;
        }
        if self.retry_at.is_some_and(|t| t <= now) {
            self.retry_at = None;
            // L'appui qui l'attendait a pu finir, sans rien d'audible.
            if self.mode == Mode::Subtitles || self.utterance.is_some() {
                self.connect();
            }
            return;
        }
        let Some(conn) = &self.conn else {
            return;
        };
        match self.mode {
            Mode::Dictation if self.utterance.is_none() && self.idle_since + IDLE_CLOSE <= now => {
                self.hang_up().await;
            }
            Mode::Subtitles if conn.opened + ROTATE_FORCE <= now => {
                // Pas de fin d'énoncé depuis 1 min 40 : rotation d'office.
                self.publish_received();
                self.rotate_session().await;
            }
            _ => {}
        }
    }

    /// Sous-titres, fermeture par Google : un passage qui la provoque à chaque
    /// fois n'est plus renvoyé ; ensuite la transcription échoue et le relais
    /// prend la suite (`false`).
    fn on_refused(&mut self, reason: &str) -> bool {
        match self.refusals.refused() {
            Refused::Retry => {}
            Refused::DropPassage => {
                let lost = self.fed.saturating_sub(self.resume_from);
                self.resume_from = self.fed;
                self.emit(SttEvent::Notice(wording::speech_lost(
                    lost as f64 / f64::from(STT_RATE),
                )));
            }
            Refused::GiveUp => {
                self.conn = None;
                self.refused = true;
                self.flush();
                self.emit(SttEvent::Failed(wording::connection_lost(reason)));
                return false;
            }
        }
        true
    }

    fn on_session(&mut self, languages: Vec<String>, smart: bool) {
        if languages != self.config.languages || smart != self.config.smart {
            self.config.languages = languages;
            self.config.smart = smart;
            self.stale = true;
        }
    }

    fn on_vocabulary(&mut self, words: Vec<String>) {
        // La liste retirée, redonnée par les réglages, ne repart pas ; une
        // autre, partie entre-temps, non plus.
        if !words.is_empty() && words == self.dropped {
            return;
        }
        let refused = words == self.refused_words;
        let words = if refused { Vec::new() } else { words };
        if words != self.config.vocabulary {
            self.dropped.clear();
            self.config.vocabulary = words;
            self.stale = true;
        }
    }

    /// Gemini ferme en 1007 sur un réglage qu'il n'accepte pas, comme sur une
    /// clé invalide : avec une liste de mots, l'appui recommence sans elle.
    fn retry_without_words(&mut self) -> bool {
        let words = std::mem::take(&mut self.config.vocabulary);
        if words.is_empty() || !self.resend() {
            self.config.vocabulary = words;
            return false;
        }
        self.dropped = words;
        true
    }

    /// Recommence l'appui en cours sur une connexion neuve ([`Self::restart`]).
    fn resend(&mut self) -> bool {
        let again = self.restart();
        if again {
            self.connect();
        }
        again
    }

    /// Remet l'appui en cours à son début, à renvoyer en entier. Une seule
    /// fois, et tant que l'appli l'attend ; jamais s'il n'est plus gardé en
    /// entier, ni après un texte.
    fn restart(&mut self) -> bool {
        let Some(u) = &mut self.utterance else {
            return false;
        };
        let too_late = u.released.is_some_and(|r| r.elapsed() > LAST_RESEND);
        if u.resent || too_late || !u.texts.is_empty() || u.from != self.recent_start {
            return false;
        }
        u.resent = true;
        u.started = false;
        u.heard = false;
        u.end_sent = false;
        u.deadline = None;
        self.sent = self.recent_start;
        self.conn = None;
        true
    }

    /// L'appui en cours échoue, sa connexion perdue.
    fn failed(&mut self, reason: &str) {
        self.keep_words();
        self.conn = None;
        if self.utterance.take().is_some() {
            self.emit(SttEvent::Failed(wording::connection_lost(reason)));
        }
    }

    /// Texte définitif reçu, la fin de l'énoncé pas encore : publié avant de
    /// changer de connexion, et son audio n'y est plus renvoyé (la phrase
    /// sortirait deux fois).
    fn publish_received(&mut self) {
        if !self.seg_text.is_empty() {
            self.flush();
            self.resume_from = self.fed;
        }
    }

    /// Connexion perdue : l'audio de l'énoncé en cours est renvoyé sur une
    /// autre ; en dictée une fois, puis il échoue.
    async fn lost(&mut self, reason: String) {
        self.conn = None;
        match self.mode {
            Mode::Dictation => {
                if !self.resend() {
                    self.failed(&reason);
                }
            }
            Mode::Subtitles => {
                self.emit(SttEvent::Notice(wording::connection_lost_reconnecting(
                    &reason,
                )));
                self.publish_received();
                self.sent = self.resume_from.max(self.recent_start);
                self.retry_at = Some(Instant::now() + self.backoff.advance());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_server::{FakeConn, FakeServer, received};
    use crate::session::connect_to;
    use crate::session::tests::serve_setup;
    use futures_util::SinkExt;
    use serde_json::Value;

    fn config() -> TranscribeConfig {
        TranscribeConfig {
            model: "gemini-3.5-transcribe-live".into(),
            languages: vec!["fr-FR".into()],
            smart: false,
            vocabulary: Vec::new(),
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

    /// Texte reçu, puis coupure avant la fin de l'énoncé : une seule phrase,
    /// et son audio ne repart pas.
    #[tokio::test]
    async fn a_sentence_already_received_is_not_sent_again() {
        let (events, received) = mpsc::channel();
        let key = "cle-de-test".to_owned();
        let notify = Arc::new(|| {});
        let mut worker = Worker::new(key, config(), Mode::Subtitles, events, notify);
        worker.fed = 48_000;
        worker.subtitle_item(Incoming::Start(Some(0.0))).await;
        // Deux morceaux chinois : réunis sans espace.
        worker.subtitle_item(Incoming::Final("你好".into())).await;
        worker.subtitle_item(Incoming::Final("世界".into())).await;
        worker.lost("fermée".into()).await;
        assert_eq!((worker.resume_from, worker.sent), (48_000, 48_000));
        let texts: Vec<String> = received
            .try_iter()
            .filter_map(|e| match e {
                SttEvent::Final { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["你好世界"]);
    }

    /// Un appui relâché à cet instant, dont le texte est en retard.
    fn waiting(released: Instant) -> Utterance {
        Utterance {
            started: true,
            released: Some(released),
            end_sent: true,
            deadline: Some(Instant::now()),
            peak: 1.0,
            ..Utterance::new(1, 0)
        }
    }

    /// Texte en retard d'un appui : la connexion est lâchée, pour qu'il ne
    /// soit pas pris pour celui de l'appui suivant.
    #[tokio::test]
    async fn an_utterance_that_times_out_drops_its_connection() {
        for (heard, texts) in [(true, Vec::new()), (false, vec!["Bonjour".to_owned()])] {
            let url = serve_setup(None).await;
            let mut ws = connect_to(&url, "cle-de-test").await.unwrap();
            let setup = setup_message(&config(), Mode::Dictation);
            ws.send(Message::text(setup)).await.unwrap();
            let (events, received) = mpsc::channel();
            let notify = Arc::new(|| {});
            let key = "cle-de-test".to_owned();
            let mut worker = Worker::new(key, config(), Mode::Dictation, events, notify);
            worker.conn = Some(Conn {
                ws,
                base: 0.0,
                opened: Instant::now(),
            });
            worker.utterance = Some(Utterance {
                heard,
                texts,
                ..waiting(Instant::now())
            });
            worker.on_deadline().await;
            assert!(worker.conn.is_none(), "connexion gardée");
            assert!(worker.utterance.is_none());
            assert!(received.try_recv().is_ok());
        }
    }

    /// Arrêt en pleine phrase : le texte à l'écran la termine, sans doublon.
    #[tokio::test]
    async fn stopping_subtitles_keeps_the_text_on_screen() {
        let (events, received) = mpsc::channel();
        let notify = Arc::new(|| {});
        let key = "cle-de-test".to_owned();
        let mut worker = Worker::new(key, config(), Mode::Subtitles, events, notify);
        worker
            .subtitle_item(Incoming::Final("Bonjour.".into()))
            .await;
        worker
            .subtitle_item(Incoming::Interim("ça va".into()))
            .await;
        worker.flush();
        worker.flush();
        let out: Vec<SttEvent> = received.try_iter().collect();
        assert!(
            matches!(&out[..], [SttEvent::Partial { .. }, SttEvent::Final { text, .. }]
                if text.contains("Bonjour.") && text.contains("ça va")),
            "{out:?}"
        );
    }

    fn worker_on(server: &FakeServer, mode: Mode) -> (Worker, mpsc::Receiver<SttEvent>) {
        let (events, received) = mpsc::channel();
        let key = "cle-de-test".to_owned();
        let mut worker = Worker::new(key, config(), mode, events, Arc::new(|| {}));
        worker.url = server.url.clone();
        (worker, received)
    }

    fn worker_with_words(server: &FakeServer) -> (Worker, mpsc::Receiver<SttEvent>) {
        let (mut worker, received) = worker_on(server, Mode::Dictation);
        worker.config.vocabulary = vec!["Hibiki".into()];
        (worker, received)
    }

    const REFUSED: Option<(u16, &str)> = Some((1007, "Invalid argument"));

    /// Une ouverture, à laquelle le service répond par `refusal` ou l'accepte.
    async fn open_attempt(
        worker: &mut Worker,
        server: &FakeServer,
        refusal: Option<(u16, &str)>,
    ) -> FakeConn {
        let answer = async {
            let mut conn = server.accept().await;
            conn.answer(refusal).await;
            conn
        };
        let result = poll_connecting(&mut worker.connecting);
        let (result, conn) = tokio::join!(result, answer);
        worker.connecting = None;
        worker.on_connected(result).await;
        conn
    }

    /// La liste part dans le réglage ; refusée, la dictée se rouvre sans elle
    /// sans perdre l'appui, et le dit au premier texte.
    #[tokio::test]
    async fn refused_words_are_dropped_and_said() {
        let server = FakeServer::start().await;
        let (mut worker, events) = worker_with_words(&server);
        worker.on_begin().await;
        let first = open_attempt(&mut worker, &server, REFUSED).await;
        assert!(worker.connecting.is_some(), "pas de second essai");
        let second = open_attempt(&mut worker, &server, None).await;
        let words = |conn: &FakeConn| {
            conn.setup["inputAudioTranscription"]["customVocabulary"][0]
                .as_str()
                .map(str::to_owned)
        };
        assert_eq!(words(&first).as_deref(), Some("Hibiki"));
        assert_eq!(words(&second), None);
        assert!(worker.conn.is_some() && worker.utterance.is_some());
        // Rien n'est encore prouvé, et la même liste ne repart pas.
        assert!(events.try_recv().is_err());
        worker.on_vocabulary(vec!["Hibiki".into()]);
        assert!(worker.config.vocabulary.is_empty() && !worker.stale);
        worker.dictation_item(Incoming::Final("bonjour".into()));
        let notices: Vec<SttEvent> = events.try_iter().collect();
        assert!(
            matches!(notices.as_slice(), [SttEvent::Notice(_)]),
            "{notices:?}"
        );
        worker.on_vocabulary(vec!["Hibiki".into()]);
        assert!(worker.config.vocabulary.is_empty() && !worker.stale);
        // Une autre liste repart, à la prochaine connexion.
        worker.on_vocabulary(vec!["Ibiki".into()]);
        assert!(worker.stale);
        // Retour à la liste refusée : l'autre n'est plus envoyée non plus.
        worker.on_vocabulary(vec!["Hibiki".into()]);
        assert!(worker.config.vocabulary.is_empty());
        // Même langue : la connexion reste ; une autre en ouvre une.
        worker.stale = false;
        let (languages, smart) = (worker.config.languages.clone(), worker.config.smart);
        worker.on_session(languages, smart);
        assert!(!worker.stale);
        worker.on_session(vec!["de-DE".into()], smart);
        assert!(worker.stale && worker.config.languages == ["de-DE"]);
    }

    /// Refus au premier son, après `setupComplete` : le son de l'appui repart
    /// sur une connexion sans la liste.
    #[tokio::test]
    async fn a_late_refusal_sends_the_sound_again() {
        let server = FakeServer::start().await;
        let (mut worker, events) = worker_with_words(&server);
        worker.on_begin().await;
        let mut first = open_attempt(&mut worker, &server, None).await;
        worker.on_audio(vec![0.5; STT_RATE as usize / 5]).await;
        first.next_sound().await.expect("premier son");
        first.close(1007, "Invalid argument").await;
        let message = next_message(worker.conn.as_mut().map(|c| &mut c.ws)).await;
        worker.on_message(message).await;
        assert!(worker.connecting.is_some(), "pas de second essai");
        let mut second = open_attempt(&mut worker, &server, None).await;
        assert!(second.setup["inputAudioTranscription"]["customVocabulary"].is_null());
        second.next_sound().await.expect("le son de l'appui");
        // L'appui dure encore : la fin d'une réponse ne le termine pas.
        worker.dictation_item(Incoming::Complete);
        assert!(worker.utterance.is_some() && events.try_recv().is_err());
    }

    /// Refusé sans la liste aussi (clé invalide…) : l'échec habituel, et la
    /// liste est gardée pour la fois suivante.
    #[tokio::test]
    async fn a_refusal_that_is_not_the_words_fails_as_before() {
        let server = FakeServer::start().await;
        let (mut worker, events) = worker_with_words(&server);
        worker.on_begin().await;
        open_attempt(&mut worker, &server, REFUSED).await;
        open_attempt(&mut worker, &server, REFUSED).await;
        assert!(worker.connecting.is_none() && worker.utterance.is_none());
        assert_eq!(worker.config.vocabulary, ["Hibiki"]);
        let said: Vec<SttEvent> = events.try_iter().collect();
        assert!(matches!(said.as_slice(), [SttEvent::Failed(_)]), "{said:?}");
    }

    /// Sans liste, le message de réglage ne change pas ; refusé, rien n'est
    /// réessayé.
    #[tokio::test]
    async fn without_words_nothing_changes() {
        assert!(!setup_message(&config(), Mode::Dictation).contains("customVocabulary"));
        let server = FakeServer::start().await;
        let (mut worker, _events) = worker_on(&server, Mode::Dictation);
        worker.on_begin().await;
        open_attempt(&mut worker, &server, REFUSED).await;
        assert!(worker.connecting.is_none());
    }

    /// Refusés pour de bon, les sous-titres ne se rouvrent plus : le relais
    /// a pris la suite.
    #[tokio::test]
    async fn refused_subtitles_stay_closed() {
        let server = FakeServer::start().await;
        let (mut worker, events) = worker_on(&server, Mode::Subtitles);
        worker.connect();
        open_attempt(&mut worker, &server, REFUSED).await;
        assert!(matches!(events.try_recv(), Ok(SttEvent::Failed(_))));
        worker.connect();
        assert!(worker.connecting.is_none());
    }

    /// La fin d'une réponse d'avant, arrivée pendant un appui, ne le termine
    /// pas.
    #[tokio::test]
    async fn a_late_end_does_not_finish_the_next_press() {
        let server = FakeServer::start().await;
        let (mut worker, events) = worker_on(&server, Mode::Dictation);
        worker.on_begin().await;
        open_attempt(&mut worker, &server, None).await;
        worker.dictation_item(Incoming::Complete);
        assert!(worker.utterance.is_some() && events.try_recv().is_err());
    }

    fn said(text: &str) -> Value {
        json!({"serverContent": {"inputTranscription": {"text": text}}})
    }

    fn heard(kind: &str, offset: &str) -> Value {
        json!({"voiceActivity": {"type": kind, "audioOffset": offset}})
    }

    /// Un appui, de bout en bout : tout son son part, jusqu'au dernier bout de
    /// bloc, et son texte revient à la fin.
    #[tokio::test]
    async fn a_dictation_goes_out_whole_and_its_text_comes_back() {
        let server = FakeServer::start().await;
        let (worker, events) = worker_on(&server, Mode::Dictation);
        let (orders, rx) = tmpsc::unbounded_channel();
        let running = tokio::spawn(worker.run(rx));
        assert!(server.stays_alone(Duration::from_millis(100)).await);
        let speech = 2 * BLOCK + BLOCK / 2;
        orders.send(Cmd::Begin).unwrap();
        orders.send(Cmd::Audio(vec![0.5; speech])).unwrap();
        orders.send(Cmd::End).unwrap();
        let mut conn = server.open().await;
        assert_eq!(conn.turn().await.len(), speech);
        conn.say(said("Bonjour à")).await;
        conn.say(said("tous.")).await;
        conn.say(json!({"serverContent": {"generationComplete": true}}))
            .await;
        assert!(matches!(
            received(&events).await,
            SttEvent::Final { id: 1, text, .. } if text == "Bonjour à tous."
        ));
        orders.send(Cmd::Stop).unwrap();
        assert!(conn.next().await.is_none(), "connexion laissée ouverte");
        running.await.unwrap();
    }

    /// Coupée en plein appui, la connexion est remplacée et tout le son y
    /// repart : un seul texte sort. Coupée encore, l'appui échoue.
    #[tokio::test]
    async fn a_press_survives_one_cut() {
        for cut_again in [false, true] {
            let server = FakeServer::start().await;
            let (worker, events) = worker_on(&server, Mode::Dictation);
            let (orders, rx) = tmpsc::unbounded_channel();
            let running = tokio::spawn(worker.run(rx));
            let half = BLOCK + BLOCK / 2;
            orders.send(Cmd::Begin).unwrap();
            orders.send(Cmd::Audio(vec![0.5; half])).unwrap();
            let mut first = server.open().await;
            first.next_sound().await.expect("premier son");
            drop(first);
            let mut second = server.open().await;
            orders.send(Cmd::Audio(vec![0.5; half])).unwrap();
            orders.send(Cmd::End).unwrap();
            assert_eq!(second.turn().await.len(), 2 * half);
            if cut_again {
                drop(second);
                assert!(matches!(received(&events).await, SttEvent::Failed(_)));
                assert!(server.stays_alone(Duration::from_millis(100)).await);
            } else {
                second.say(said("Bonjour.")).await;
                second
                    .say(json!({"serverContent": {"generationComplete": true}}))
                    .await;
                assert!(matches!(
                    received(&events).await,
                    SttEvent::Final { id: 1, text, .. } if text == "Bonjour."
                ));
            }
            orders.send(Cmd::Stop).unwrap();
            running.await.unwrap();
            assert!(events.try_iter().next().is_none(), "un texte de trop");
        }
    }

    /// L'ouverture ratée en passant (réveil, changement de réseau) est refaite
    /// une fois, et tout l'appui y part ; ratée encore, il échoue. Un appui
    /// silencieux ne rouvre rien.
    #[tokio::test]
    async fn a_press_survives_a_failed_opening() {
        for (audible, fails_again) in [(true, false), (true, true), (false, false)] {
            let server = FakeServer::start().await;
            let (worker, events) = worker_on(&server, Mode::Dictation);
            let (orders, rx) = tmpsc::unbounded_channel();
            let running = tokio::spawn(worker.run(rx));
            let speech = 2 * BLOCK;
            orders.send(Cmd::Begin).unwrap();
            let loud = if audible { 0.5 } else { 0.0 };
            orders.send(Cmd::Audio(vec![loud; speech])).unwrap();
            server.refuse(503).await;
            orders.send(Cmd::End).unwrap();
            if !audible {
                assert!(matches!(
                    received(&events).await,
                    SttEvent::Final { text, .. } if text.is_empty()
                ));
                assert!(server.stays_alone(REOPEN_AFTER * 2).await);
            } else if fails_again {
                server.refuse(503).await;
                assert!(matches!(received(&events).await, SttEvent::Failed(_)));
                assert!(server.stays_alone(REOPEN_AFTER * 2).await);
            } else {
                let mut conn = server.open().await;
                assert_eq!(conn.turn().await.len(), speech);
                conn.say(said("Bonjour.")).await;
                conn.say(json!({"serverContent": {"generationComplete": true}}))
                    .await;
                assert!(matches!(
                    received(&events).await,
                    SttEvent::Final { id: 1, text, .. } if text == "Bonjour."
                ));
            }
            orders.send(Cmd::Stop).unwrap();
            running.await.unwrap();
            assert!(events.try_iter().next().is_none(), "un événement de trop");
        }
    }

    /// Rien du tout après l'appui : la connexion était morte, il repart sur
    /// une autre ; pas s'il n'est plus gardé en entier.
    #[tokio::test]
    async fn a_press_nobody_heard_goes_out_again() {
        let server = FakeServer::start().await;
        for kept in [true, false] {
            let (mut worker, events) = worker_on(&server, Mode::Dictation);
            worker.utterance = Some(waiting(Instant::now()));
            worker.recent_start = usize::from(!kept);
            worker.on_deadline().await;
            assert_eq!(worker.connecting.is_some(), kept);
            assert_eq!(worker.utterance.is_some(), kept);
            assert_eq!(events.try_recv().is_err(), kept);
        }
    }

    /// Connexion perdue longtemps après le relâchement : la reprise finirait
    /// après l'attente de l'appli, qui passe tout de suite au relais.
    #[tokio::test]
    async fn a_press_lost_too_late_does_not_go_out_again() {
        let server = FakeServer::start().await;
        for (seconds, again) in [(7, true), (9, false)] {
            let (mut worker, events) = worker_on(&server, Mode::Dictation);
            worker.utterance = Some(waiting(Instant::now() - Duration::from_secs(seconds)));
            worker.lost("fermée".into()).await;
            assert_eq!(worker.connecting.is_some(), again, "{seconds} s");
            assert_eq!(events.try_recv().is_err(), again, "{seconds} s");
        }
    }

    /// Google écrit encore : l'attente repart, 10 s au plus après le
    /// relâchement, et ne raccourcit jamais.
    #[tokio::test]
    async fn text_still_coming_delays_the_failure() {
        let server = FakeServer::start().await;
        let (mut worker, _events) = worker_on(&server, Mode::Dictation);
        let now = Instant::now();
        let mut after = |released: Instant, deadline: Instant| {
            worker.utterance = Some(Utterance {
                deadline: Some(deadline),
                ..waiting(released)
            });
            worker.dictation_item(Incoming::Interim("Bon".into()));
            worker.utterance.take().unwrap().deadline.unwrap()
        };
        assert!(after(now, now) >= now + FINAL_TIMEOUT);
        let long_ago = now - Duration::from_secs(9);
        assert_eq!(after(long_ago, now), long_ago + STILL_WRITING);
        let late = now + Duration::from_secs(4);
        assert_eq!(after(long_ago, late), late);
    }

    /// Un appui commencé avant la réponse du précédent : la connexion change,
    /// et le texte en retard n'y entre pas.
    #[tokio::test]
    async fn a_press_never_gets_the_text_of_the_one_before() {
        let server = FakeServer::start().await;
        let (mut worker, _events) = worker_on(&server, Mode::Dictation);
        worker.on_begin().await;
        let _first = open_attempt(&mut worker, &server, None).await;
        assert!(worker.conn.is_some());
        worker.on_begin().await;
        assert!(worker.conn.is_none() && worker.connecting.is_some());
        assert_eq!(worker.utterance.as_ref().map(|u| u.id), Some(2));
    }

    /// Sous-titres : ouverts sans attendre de son ; après une coupure, l'audio
    /// repart de la fin de la dernière phrase écrite, ni plus ni moins.
    #[tokio::test]
    async fn subtitles_resume_after_the_last_written_sentence() {
        let server = FakeServer::start().await;
        let (worker, events) = worker_on(&server, Mode::Subtitles);
        let (orders, rx) = tmpsc::unbounded_channel();
        let running = tokio::spawn(worker.run(rx));
        let mut first = server.open().await;
        let level = |i: usize| i as f32 / 100.0;
        let speech = (1..=10).flat_map(|i| vec![level(i); BLOCK]).collect();
        orders.send(Cmd::Audio(speech)).unwrap();
        for _ in 0..10 {
            first.next_sound().await.expect("connexion fermée");
        }
        first.say(heard("ACTIVITY_START", "0.100s")).await;
        first.say(said("Bonjour.")).await;
        first.say(heard("ACTIVITY_END", "0.800s")).await;
        let written = received(&events).await;
        assert!(
            matches!(&written, SttEvent::Final { text, start: Some(s), end: Some(e), .. }
                if text == "Bonjour." && (*s, *e) == (0.1, 0.8)),
            "{written:?}"
        );
        drop(first);
        assert!(matches!(received(&events).await, SttEvent::Notice(_)));
        let mut second = server.open().await;
        let again = second.next_sound().await.expect("connexion fermée");
        assert!((again[0] - level(9)).abs() < 1e-3, "{}", again[0]);
        // Les instants du service, repartis de zéro, sont ramenés au flux.
        second.next_sound().await.expect("connexion fermée");
        second.say(heard("ACTIVITY_START", "0.100s")).await;
        second.say(said("La suite.")).await;
        second.say(heard("ACTIVITY_END", "0.200s")).await;
        let written = received(&events).await;
        assert!(
            matches!(&written, SttEvent::Final { start: Some(s), end: Some(e), .. }
                if (s - 0.9).abs() < 1e-9 && (e - 1.0).abs() < 1e-9),
            "{written:?}"
        );
        orders.send(Cmd::Finish).unwrap();
        running.await.unwrap();
    }
}
