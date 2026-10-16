//! Ouverture d'une connexion WebSocket à la Live API.

use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config, tungstenite};

use crate::protocol::WS_ENDPOINT;

/// Taille maximale d'un message (ou d'une trame) du serveur : un bloc audio
/// pèse ~16 Ko en base64 (250 ms) ; 4 Mio ≈ 60 s d'audio. Au-delà, la
/// connexion échoue au lieu d'allouer sans borne (défaut de tungstenite : 64 Mio).
const MAX_MESSAGE: usize = 4 << 20;

pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("requête WebSocket invalide : {0}")]
    Request(String),
    #[error("refus HTTP {status} : {body}")]
    Http { status: u16, body: String },
    #[error("connexion WebSocket : {0}")]
    WebSocket(String),
}

/// Installe le fournisseur cryptographique de rustls (ring) pour le processus.
/// Sans effet s'il y en a déjà un.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Masque `secret` dans un texte destiné aux logs.
pub fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_owned()
    } else {
        text.replace(secret, "***")
    }
}

/// Ouvre la connexion ; le message `setup` reste à envoyer. La clé passe
/// dans l'en-tête `x-goog-api-key` (vérifié au spike S-a), jamais dans l'URL.
pub async fn connect(api_key: &str) -> Result<WsStream, ConnectError> {
    connect_to(WS_ENDPOINT, api_key).await
}

async fn connect_to(url: &str, api_key: &str) -> Result<WsStream, ConnectError> {
    let mut request = url
        .into_client_request()
        .map_err(|e| ConnectError::Request(e.to_string()))?;
    let value = HeaderValue::from_str(api_key)
        .map_err(|_| ConnectError::Request("clé API invalide pour un en-tête HTTP".into()))?;
    request.headers_mut().insert("x-goog-api-key", value);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    match connect_async_with_config(request, Some(config), false).await {
        Ok((ws, _response)) => Ok(ws),
        Err(tungstenite::Error::Http(response)) => Err(ConnectError::Http {
            status: response.status().as_u16(),
            body: redact(
                &String::from_utf8_lossy(response.body().as_deref().unwrap_or_default()),
                api_key,
            ),
        }),
        Err(e) => Err(ConnectError::WebSocket(redact(&e.to_string(), api_key))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    /// Serveur WebSocket local qui envoie ces messages texte à la connexion.
    async fn serve(messages: Vec<String>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            for m in messages {
                if ws.send(Message::text(m)).await.is_err() {
                    return;
                }
            }
            // Laisse le client lire avant de fermer.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        });
        url
    }

    #[tokio::test]
    async fn oversized_server_message_is_refused() {
        let url = serve(vec!["a".repeat(1_000), "b".repeat(MAX_MESSAGE + 1)]).await;
        let mut ws = connect_to(&url, "cle-de-test").await.unwrap();
        let first = ws.next().await.unwrap().unwrap();
        assert_eq!(first.into_text().unwrap().len(), 1_000);
        let error = ws.next().await.unwrap().unwrap_err();
        assert!(matches!(error, tungstenite::Error::Capacity(_)), "{error}");
    }

    #[test]
    fn redact_masks_every_occurrence() {
        assert_eq!(redact("a?key=S3CR3T&b=S3CR3T", "S3CR3T"), "a?key=***&b=***");
        assert_eq!(redact("rien", ""), "rien");
    }
}
