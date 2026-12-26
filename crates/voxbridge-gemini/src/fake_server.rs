//! Faux service Live pour les essais : chacun décide, connexion par connexion,
//! de ce que le service répond. Tout reste sur cette machine.

use std::sync::mpsc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use voxbridge_core::pcm;

use crate::live::BLOCK;

/// Attente la plus longue : large, une machine chargée ne fait pas échouer.
pub(crate) const PATIENCE: Duration = Duration::from_secs(20);

pub(crate) async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    match tokio::time::timeout(PATIENCE, wait).await {
        Ok(got) => got,
        Err(_) => panic!("toujours pas : {what}"),
    }
}

/// Prochain événement d'un moteur, attendu sans bloquer le service.
pub(crate) async fn received<T>(events: &mpsc::Receiver<T>) -> T {
    within("un événement", async {
        loop {
            match events.try_recv() {
                Ok(event) => return event,
                Err(mpsc::TryRecvError::Empty) => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(mpsc::TryRecvError::Disconnected) => panic!("moteur parti"),
            }
        }
    })
    .await
}

pub(crate) struct FakeServer {
    listener: TcpListener,
    pub(crate) url: String,
}

impl FakeServer {
    pub(crate) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        Self { listener, url }
    }

    /// Connexion suivante, avant la montée en WebSocket.
    pub(crate) async fn knock(&self) -> TcpStream {
        let next = within("une connexion", self.listener.accept());
        next.await.unwrap().0
    }

    /// Connexion suivante, son setup lu ; rien n'y est encore répondu.
    pub(crate) async fn accept(&self) -> FakeConn {
        let stream = self.knock().await;
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let setup = within("le setup", ws.next()).await.unwrap().unwrap();
        let mut setup: Value = serde_json::from_str(setup.to_text().unwrap()).unwrap();
        FakeConn {
            ws,
            setup: setup["setup"].take(),
        }
    }

    /// Connexion suivante, son setup accepté.
    pub(crate) async fn open(&self) -> FakeConn {
        let mut conn = self.accept().await;
        conn.answer(None).await;
        conn
    }

    /// Refuse la connexion suivante à l'ouverture.
    // Le type d'erreur est celui de tungstenite.
    #[allow(clippy::result_large_err)]
    pub(crate) async fn refuse(&self, status: u16) {
        let stream = self.knock().await;
        let refusal = |_: &Request, _: Response| -> Result<Response, ErrorResponse> {
            let mut answer = ErrorResponse::new(Some("refus de l'essai".into()));
            *answer.status_mut() = status.try_into().unwrap();
            Err(answer)
        };
        let refused = tokio_tungstenite::accept_hdr_async(stream, refusal).await;
        assert!(refused.is_err());
    }

    /// Personne ne se connecte pendant `quiet`.
    pub(crate) async fn stays_alone(&self, quiet: Duration) -> bool {
        tokio::time::timeout(quiet, self.listener.accept())
            .await
            .is_err()
    }
}

/// Une connexion reçue ; la lâcher la coupe sans fermeture.
pub(crate) struct FakeConn {
    ws: WebSocketStream<TcpStream>,
    pub(crate) setup: Value,
}

impl FakeConn {
    pub(crate) async fn say(&mut self, message: Value) {
        self.ws
            .send(Message::text(message.to_string()))
            .await
            .unwrap();
    }

    /// Répond au setup : accepté, ou refusé avec ce code et ce motif.
    pub(crate) async fn answer(&mut self, refusal: Option<(u16, &str)>) {
        match refusal {
            None => self.say(json!({"setupComplete": {}})).await,
            Some((code, reason)) => self.close(code, reason).await,
        }
    }

    pub(crate) async fn close(&mut self, code: u16, reason: &str) {
        let frame = CloseFrame {
            code: code.into(),
            reason: reason.into(),
        };
        self.ws.close(Some(frame)).await.unwrap();
    }

    /// Attend que l'autre bout coupe sans fermer.
    pub(crate) async fn cut(mut self) {
        loop {
            match within("la coupure", self.ws.next()).await {
                Some(Ok(Message::Close(_))) => panic!("fermée proprement"),
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return,
            }
        }
    }

    /// Message suivant ; rien une fois la connexion fermée proprement.
    pub(crate) async fn next(&mut self) -> Option<Value> {
        loop {
            let message = within("un message", self.ws.next()).await?;
            match message.expect("connexion coupée sans fermeture") {
                Message::Text(text) => return Some(serde_json::from_str(&text).unwrap()),
                Message::Close(_) => return None,
                _ => {}
            }
        }
    }

    /// Une prise de parole entière, de `activityStart` à `activityEnd` : ses
    /// échantillons.
    pub(crate) async fn turn(&mut self) -> Vec<f32> {
        let first = self.next().await.expect("connexion fermée");
        assert!(first["realtimeInput"]["activityStart"].is_object());
        let mut samples = Vec::new();
        loop {
            let message = self.next().await.expect("connexion fermée");
            let input = &message["realtimeInput"];
            if input["activityEnd"].is_object() {
                return samples;
            }
            samples.extend(sound(&message).expect("ni son ni fin"));
        }
    }

    /// Bloc de son suivant ; rien une fois la connexion fermée proprement.
    pub(crate) async fn next_sound(&mut self) -> Option<Vec<f32>> {
        loop {
            if let Some(samples) = sound(&self.next().await?) {
                return Some(samples);
            }
        }
    }
}

/// Le son d'un message du client, s'il en porte : 100 ms au plus, comme la
/// documentation le demande.
fn sound(message: &Value) -> Option<Vec<f32>> {
    let data = message["realtimeInput"]["audio"]["data"].as_str()?;
    let samples = pcm::decode_pcm16le_base64(data).unwrap();
    assert!(samples.len() <= BLOCK, "bloc de {}", samples.len());
    Some(samples)
}
