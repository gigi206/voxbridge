//! Ouverture d'une connexion WebSocket à la Live API.

use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite};

use crate::protocol::WS_ENDPOINT;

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
    let mut request = WS_ENDPOINT
        .into_client_request()
        .map_err(|e| ConnectError::Request(e.to_string()))?;
    let value = HeaderValue::from_str(api_key)
        .map_err(|_| ConnectError::Request("clé API invalide pour un en-tête HTTP".into()))?;
    request.headers_mut().insert("x-goog-api-key", value);
    match connect_async(request).await {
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

    #[test]
    fn redact_masks_every_occurrence() {
        assert_eq!(redact("a?key=S3CR3T&b=S3CR3T", "S3CR3T"), "a?key=***&b=***");
        assert_eq!(redact("rien", ""), "rien");
    }
}
