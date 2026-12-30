//! Ouverture d'une connexion WebSocket à la Live API.

use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config, tungstenite};

use voxbridge_core::i18n::{net_reason, tr};

use crate::http::body_error;
use crate::protocol::WS_ENDPOINT;
use crate::wording;

/// Taille maximale d'un message (ou d'une trame) du serveur : un bloc audio
/// pèse ~16 Ko en base64 (250 ms) ; 4 Mio ≈ 60 s d'audio. Au-delà, la
/// connexion échoue au lieu d'allouer sans borne (défaut de tungstenite : 64 Mio).
const MAX_MESSAGE: usize = 4 << 20;

pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn bad_request(e: &str) -> String {
    tr!("gemini_session.invalid_websocket_request")
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{}", bad_request(.0))]
    Request(String),
    #[error("{}", wording::http_refusal(*.status, .message))]
    Http { status: u16, message: String },
    /// La cause, déjà en clair ([`net_reason`]).
    #[error("{0}")]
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

/// Cause d'une erreur de connexion, dans la langue de l'interface (le texte de
/// la bibliothèque est en anglais) et sans la clé.
pub(crate) fn cause(e: &tungstenite::Error, api_key: &str) -> String {
    use tungstenite::error::{Error, ProtocolError};
    match e {
        Error::Io(e) => redact(&net_reason(e), api_key),
        Error::ConnectionClosed
        | Error::AlreadyClosed
        | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
            tr!("i18n.connection_lost").to_owned()
        }
        e => redact(&tr!("i18n.network_error"), api_key),
    }
}

/// Fermeture qui refuse une connexion avant son setup : 1007 (clé API
/// invalide, setup refusé ; vérifié avec une clé bidon).
pub(crate) fn is_refusal_close(reason: &str) -> bool {
    reason == "1007" || reason.starts_with("1007 ")
}

/// Langue cible refusée : fermeture 1007 qui n'arrive qu'après
/// `setupComplete`, au premier audio (essai du 2026-12-16, Gemini 3.5 et 4).
pub(crate) fn is_language_refusal(reason: &str) -> bool {
    is_refusal_close(reason) && reason.contains("target_language_code")
}

/// Refus HTTP définitif à l'ouverture (hors délai, conflit et limite de débit).
pub(crate) fn is_permanent_http(status: u16) -> bool {
    (400..500).contains(&status) && !matches!(status, 408 | 409 | 429)
}

/// Ouvre la connexion ; le message `setup` reste à envoyer. La clé passe
/// dans l'en-tête `x-goog-api-key` (vérifié au spike S-a), jamais dans l'URL.
/// Un journal ne doit pas suivre `tungstenite` au niveau trace : il écrit la
/// demande d'ouverture, en-têtes compris.
pub async fn connect(api_key: &str) -> Result<WsStream, ConnectError> {
    connect_to(WS_ENDPOINT, api_key).await
}

pub(crate) async fn connect_to(url: &str, api_key: &str) -> Result<WsStream, ConnectError> {
    let mut request = url
        .into_client_request()
        .map_err(|e| ConnectError::Request(e.to_string()))?;
    let value = HeaderValue::from_str(api_key)
        .map_err(|_| ConnectError::Request(tr!("gemini_session.api_key_not_valid_in_an").into()))?;
    request.headers_mut().insert("x-goog-api-key", value);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    match connect_async_with_config(request, Some(config), false).await {
        Ok((ws, _response)) => Ok(ws),
        Err(tungstenite::Error::Http(response)) => Err(refusal(&response, api_key)),
        Err(e) => Err(ConnectError::WebSocket(cause(&e, api_key))),
    }
}

/// Refus d'ouvrir la WebSocket. Son corps n'est lu qu'avec les en-têtes : coupé,
/// il est montré tel quel.
fn refusal(response: &tungstenite::http::Response<Option<Vec<u8>>>, api_key: &str) -> ConnectError {
    let body = String::from_utf8_lossy(response.body().as_deref().unwrap_or_default());
    ConnectError::Http {
        status: response.status().as_u16(),
        message: body_error(&redact(&body, api_key)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    use crate::fake_server::FakeServer;

    #[test]
    fn permanent_refusals() {
        assert!(is_language_refusal(
            "1007 target_language_code is not a valid BCP-47 language code. Use a supported \
             code such as \"es\" or \"en-US\"."
        ));
        assert!(!is_language_refusal("1007 API key not valid"));
        assert!(is_refusal_close(
            "1007 API key not valid. Please pass a valid API key."
        ));
        assert!(is_refusal_close("1007"));
        assert!(!is_refusal_close("10070 autre"));
        assert!(!is_refusal_close("1008 Connection aborted"));
        assert!(!is_refusal_close("1000 "));
        assert!([400, 401, 403, 404].into_iter().all(is_permanent_http));
        assert!(![408, 409, 429, 500, 503].into_iter().any(is_permanent_http));
    }

    /// Le message du refus, pas son JSON ; un corps coupé reste tel quel.
    #[test]
    fn a_refused_connection_gives_its_message() {
        let told = |body: &str| {
            let response = tungstenite::http::Response::builder()
                .status(403)
                .body(Some(body.as_bytes().to_vec()))
                .unwrap();
            refusal(&response, "secrète").to_string()
        };
        let whole = r#"{"error":{"code":403,"message":"API key secrète blocked."}}"#;
        assert_eq!(told(whole), "refus HTTP 403\u{a0}: API key *** blocked.");
        assert!(told(r#"{"error":{"code":403,"mess"#).ends_with(r#""mess"#));
    }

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

    /// Service local qui accepte le setup de sa connexion, ou la ferme avec ce
    /// code et ce motif.
    pub(crate) async fn serve_setup(refusal: Option<(u16, &'static str)>) -> String {
        let server = FakeServer::start().await;
        let url = server.url.clone();
        tokio::spawn(async move {
            let mut conn = server.accept().await;
            conn.answer(refusal).await;
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        });
        url
    }

    #[test]
    fn a_cut_connection_is_told_in_plain_words() {
        use tungstenite::error::{Error, ProtocolError};
        for e in [
            Error::Protocol(ProtocolError::ResetWithoutClosingHandshake),
            Error::Io(std::io::ErrorKind::ConnectionReset.into()),
        ] {
            assert_eq!(cause(&e, "cle"), "connexion coupée");
            assert_eq!(wording::lost_by(&e), "perdue");
        }
        let gone = Error::Io(std::io::ErrorKind::NetworkUnreachable.into());
        let why = wording::connection_lost(&wording::lost_by(&gone));
        assert_eq!(
            why,
            format!("Gemini\u{a0}: connexion perdue ({})", cause(&gone, ""))
        );
    }

    #[test]
    fn redact_masks_every_occurrence() {
        assert_eq!(redact("a?key=S3CR3T&b=S3CR3T", "S3CR3T"), "a?key=***&b=***");
        assert_eq!(redact("rien", ""), "rien");
    }
}
