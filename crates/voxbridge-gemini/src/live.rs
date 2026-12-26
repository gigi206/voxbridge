//! Socle des sessions de transcription en direct ([`crate::stt`] et
//! [`crate::turns`]) : un thread à part, l'ouverture d'une connexion, des
//! envois et une fermeture bornés, l'attente avant un nouvel essai.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc as tmpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use voxbridge_core::i18n::tr;
use voxbridge_core::stt::{STT_RATE, SttEvent};

use crate::protocol::ServerMessage;
use crate::session::{self, ConnectError, WsStream, is_permanent_http, is_refusal_close};
use crate::wording;

/// Bloc envoyé : 100 ms.
pub(crate) const BLOCK: usize = STT_RATE as usize / 10;
/// Attente du texte après un `activityEnd` (mesuré : 0,25 à 0,8 s).
pub(crate) const FINAL_TIMEOUT: Duration = Duration::from_secs(3);
/// Connexion fermée après ce délai sans rien à dire (le serveur ferme à 60 s).
pub(crate) const IDLE_CLOSE: Duration = Duration::from_secs(50);
/// Nouvelle session passé ce délai (limite de 10 min par session).
pub(crate) const ROTATE_AFTER: Duration = Duration::from_secs(8 * 60);
/// Audio gardé pour le renvoyer à une nouvelle session (rotation, coupure) :
/// 30 s en perdait le début (énoncé de 40 s).
pub(crate) const KEEP_SECONDS: usize = 90;
/// Reconnexion après une coupure : 1 s, puis doublé jusqu'à 30 s.
pub(crate) const RETRY_MAX: Duration = Duration::from_secs(30);
/// Envoi ou fermeture : au-delà, connexion tenue pour perdue. Sur une
/// connexion morte sans être fermée (changement de réseau), ils attendraient
/// sans fin, et plus aucune échéance ne passerait.
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// Ouverture entière : connexion (TLS, montée en WebSocket) et `setupComplete`,
/// 0,25 à 0,56 s d'habitude (mesuré pour la traduction, même délai qu'elle).
/// Le 2026-10-20, connexions TLS restées sans réponse 14 à 82 s (alors sans
/// limite) : voie muette, sans erreur ; un nouvel essai aboutit en général.
pub(crate) const OPEN_TIMEOUT: Duration = Duration::from_secs(4);

/// Démarre `work` dans son propre thread (runtime tokio à un fil), avec les
/// commandes qu'on lui enverra ; un runtime refusé arrive en
/// [`SttEvent::Failed`].
pub(crate) fn spawn_worker<C, W, F>(
    name: &str,
    events: mpsc::Sender<SttEvent>,
    notify: Arc<dyn Fn() + Send + Sync>,
    work: W,
) -> std::io::Result<tmpsc::UnboundedSender<C>>
where
    C: Send + 'static,
    W: FnOnce(
            mpsc::Sender<SttEvent>,
            Arc<dyn Fn() + Send + Sync>,
            tmpsc::UnboundedReceiver<C>,
        ) -> F
        + Send
        + 'static,
    F: Future<Output = ()>,
{
    let (tx, rx) = tmpsc::unbounded_channel();
    std::thread::Builder::new()
        .name(name.into())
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
            runtime.block_on(work(events, notify, rx));
        })?;
    Ok(tx)
}

/// Fermetures par Google d'affilée, sans aucun texte entre elles, avant de
/// renoncer au passage en cours ; au double, à la transcription (le relais
/// prend la suite).
const REFUSALS_PER_PASSAGE: u32 = 3;

/// Refus d'affilée de Google.
#[derive(Debug, Default)]
pub(crate) struct Refusals(u32);

/// Que faire du passage pendant lequel Google vient de fermer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Le renvoyer.
    Retry,
    /// L'abandonner.
    DropPassage,
    /// Plus rien n'y passe.
    GiveUp,
}

impl Refusals {
    pub(crate) fn refused(&mut self) -> Refused {
        self.0 += 1;
        match self.0 {
            n if n >= 2 * REFUSALS_PER_PASSAGE => Refused::GiveUp,
            REFUSALS_PER_PASSAGE => Refused::DropPassage,
            _ => Refused::Retry,
        }
    }

    /// Un texte est arrivé : le compte repart.
    pub(crate) fn answered(&mut self) {
        self.0 = 0;
    }
}

/// Fermeture qui vient d'un refus de Google (quota, précondition, demande
/// rejetée), non d'une fin normale de connexion.
pub(crate) fn is_refusal(frame: Option<&CloseFrame>) -> bool {
    frame.is_none_or(|f| !matches!(u16::from(f.code), 1000 | 1001))
}

/// Attente avant le prochain essai, doublée à chaque fois.
pub(crate) struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Self(Duration::from_secs(1))
    }
}

impl Backoff {
    /// Attente à respecter maintenant ; la suivante sera double.
    pub(crate) fn advance(&mut self) -> Duration {
        let wait = self.0;
        self.0 = (wait * 2).min(RETRY_MAX);
        wait
    }

    /// Connexion aboutie : la prochaine coupure repart d'une seconde.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

pub(crate) type Connecting = Pin<Box<dyn Future<Output = Result<WsStream, OpenError>> + Send>>;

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

/// Ouverture à attendre, échouée passé [`OPEN_TIMEOUT`].
pub(crate) fn opening(url: &str, api_key: &str, setup: String) -> Connecting {
    let (url, api_key) = (url.to_owned(), api_key.to_owned());
    Box::pin(async move { open_to(&url, api_key, setup, OPEN_TIMEOUT).await })
}

/// Connexion et setup ; `Ok` au `setupComplete`, échec passé `limit`.
pub(crate) async fn open_to(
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
            OpenError::passing(wording::sending_setup(&session::cause(&e, &api_key)))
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
                            message: tr!("gemini_stt.refusal", code = f.code, reason = f.reason),
                        },
                    ));
                }
                Ok(_) => {}
                Err(e) => return Err(OpenError::passing(session::cause(&e, &api_key))),
            }
        }
        Err(OpenError::passing(tr!(
            "gemini_stt.connection_closed_before_the_setup"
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

/// Texte JSON d'une trame (texte ou binaire).
pub(crate) fn message_text(message: &Message) -> String {
    match message {
        Message::Text(text) => text.to_string(),
        Message::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        _ => String::new(),
    }
}

/// Envoi borné. `Err` : la connexion est perdue ([`wording::lost_by`]) ; elle
/// est à lâcher sans la fermer.
pub(crate) async fn send(ws: &mut WsStream, text: String) -> Result<(), String> {
    send_within(ws, text, WRITE_TIMEOUT).await
}

async fn send_within(ws: &mut WsStream, text: String, limit: Duration) -> Result<(), String> {
    match tokio::time::timeout(limit, ws.send(Message::text(text))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(wording::lost_by(&e)),
        Err(_) => Err(wording::lost_while_sending()),
    }
}

/// Fermeture propre, bornée.
pub(crate) async fn close(ws: WsStream) {
    close_within(ws, WRITE_TIMEOUT).await;
}

async fn close_within(mut ws: WsStream, limit: Duration) {
    // Connexion qu'on quitte : un échec ou un délai n'y change rien.
    let _ = tokio::time::timeout(limit, ws.close(None)).await;
}

pub(crate) async fn poll_connecting(
    connecting: &mut Option<Connecting>,
) -> Result<WsStream, OpenError> {
    match connecting {
        Some(future) => future.await,
        None => std::future::pending().await,
    }
}

/// Prochain message de la connexion ; sans connexion, n'arrive jamais.
pub(crate) async fn next_message(ws: Option<&mut WsStream>) -> Option<Result<Message, String>> {
    match ws {
        Some(ws) => ws.next().await.map(|r| r.map_err(|e| wording::lost_by(&e))),
        None => std::future::pending().await,
    }
}

pub(crate) async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::serve_setup;

    #[tokio::test]
    async fn only_a_refused_key_or_setup_is_permanent() {
        let refused = open_to_owned(serve_setup(Some((1007, "API key not valid."))).await)
            .await
            .unwrap_err();
        assert!(refused.permanent, "{refused}");
        assert_eq!(refused.message, "refus 1007\u{a0}: API key not valid.");
        // Erreur interne de Google : passagère, nouvel essai.
        let internal = open_to_owned(serve_setup(Some((1011, "Internal error"))).await)
            .await
            .unwrap_err();
        assert!(!internal.permanent, "{internal}");
        assert!(open_to_owned(serve_setup(None).await).await.is_ok());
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

    /// Serveur qui accepte la connexion puis ne lit plus rien : le tampon
    /// d'envoi se remplit, comme sur un réseau disparu sans fermeture.
    #[tokio::test]
    async fn a_server_that_stops_reading_cannot_hold_the_session() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            std::future::pending::<()>().await;
        });
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let limit = Duration::from_millis(200);
        let block = "x".repeat(1 << 20);
        let t = std::time::Instant::now();
        let mut lost = None;
        for _ in 0..64 {
            if let Err(reason) = send_within(&mut ws, block.clone(), limit).await {
                lost = Some(reason);
                break;
            }
        }
        assert_eq!(lost, Some(wording::lost_while_sending()));
        close_within(ws, limit).await;
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn the_wait_doubles_up_to_its_limit() {
        let mut wait = Backoff::default();
        let seen: Vec<u64> = (0..7).map(|_| wait.advance().as_secs()).collect();
        assert_eq!(seen, [1, 2, 4, 8, 16, 30, 30]);
        wait.reset();
        assert_eq!(wait.advance().as_secs(), 1);
    }
}
