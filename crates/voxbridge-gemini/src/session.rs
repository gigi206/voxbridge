//! Ouverture d'une connexion WebSocket à la Live API.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config, tungstenite};

use voxbridge_core::i18n::tr;

use crate::protocol::{self, ServerMessage, SetupParams, WS_ENDPOINT};
use crate::wording;

/// Taille maximale d'un message (ou d'une trame) du serveur : un bloc audio
/// pèse ~16 Ko en base64 (250 ms) ; 4 Mio ≈ 60 s d'audio. Au-delà, la
/// connexion échoue au lieu d'allouer sans borne (défaut de tungstenite : 64 Mio).
const MAX_MESSAGE: usize = 4 << 20;
/// Attente maximale du `setupComplete` lors d'une vérification de clé.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn bad_request(e: &str) -> String {
    tr!(
        format!("requête WebSocket invalide : {e}"),
        format!("invalid WebSocket request: {e}"),
        format!("WebSocket 请求无效：{e}"),
    )
}

fn websocket(e: &str) -> String {
    tr!(
        format!("connexion WebSocket : {e}"),
        format!("WebSocket connection: {e}"),
        format!("WebSocket 连接：{e}"),
    )
}

fn no_reason() -> String {
    tr!(
        "connexion fermée sans motif",
        "connection closed without a reason",
        "连接无故关闭",
    )
    .to_owned()
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{}", bad_request(.0))]
    Request(String),
    #[error("{}", wording::http_refusal(*.status, .body))]
    Http { status: u16, body: String },
    #[error("{}", websocket(.0))]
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
pub async fn connect(api_key: &str) -> Result<WsStream, ConnectError> {
    connect_to(WS_ENDPOINT, api_key).await
}

pub(crate) async fn connect_to(url: &str, api_key: &str) -> Result<WsStream, ConnectError> {
    let mut request = url
        .into_client_request()
        .map_err(|e| ConnectError::Request(e.to_string()))?;
    let value = HeaderValue::from_str(api_key).map_err(|_| {
        ConnectError::Request(
            tr!(
                "clé API invalide pour un en-tête HTTP",
                "API key not valid in an HTTP header",
                "API 密钥无法用作 HTTP 标头",
            )
            .into(),
        )
    })?;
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

/// Vérifie une clé sans envoyer d'audio : connexion et setup (modèle, langue
/// cible), `Ok` au `setupComplete`. Une clé invalide est refusée par une
/// fermeture 1007 « API key not valid » (vérifié avec une clé bidon).
pub fn check_key(api_key: &str, model: &str) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(check_key_at(WS_ENDPOINT, api_key, model))
}

async fn check_key_at(url: &str, api_key: &str, model: &str) -> Result<(), String> {
    let mut ws = connect_to(url, api_key).await.map_err(|e| e.to_string())?;
    let setup = protocol::setup_message(&SetupParams {
        model: model.to_owned(),
        target_language_code: "fr".into(),
        echo_target_language: false,
        session_resumption: false,
        resume_handle: None,
        context_window_compression: None,
    });
    if let Err(e) = ws.send(Message::text(setup)).await {
        return Err(wording::sending_setup(&redact(&e.to_string(), api_key)));
    }
    let answer = tokio::time::timeout(CHECK_TIMEOUT, async {
        loop {
            let text = match ws.next().await {
                Some(Ok(Message::Text(t))) => t.to_string(),
                Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                Some(Ok(Message::Close(frame))) => {
                    return Err(
                        frame.map_or_else(no_reason, |f| format!("{} {}", f.code, f.reason))
                    );
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(redact(&e.to_string(), api_key)),
                None => return Err(wording::connection_closed()),
            };
            if ServerMessage::parse(&text).is_ok_and(|m| m.setup_complete.is_some()) {
                return Ok(());
            }
        }
    })
    .await
    .unwrap_or_else(|_| Err(wording::no_answer_in(CHECK_TIMEOUT)));
    let _ = ws.close(None).await;
    answer
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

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

    /// Serveur local qui lit le setup puis répond par `reply` (texte, ou
    /// fermeture avec ce code et ce motif).
    pub(crate) async fn serve_setup(reply: Result<&'static str, (u16, &'static str)>) -> String {
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let setup = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(setup.contains("\"setup\""), "{setup}");
            let _ = match reply {
                Ok(text) => ws.send(Message::text(text)).await,
                Err((code, reason)) => {
                    ws.close(Some(CloseFrame {
                        code: code.into(),
                        reason: reason.into(),
                    }))
                    .await
                }
            };
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        });
        url
    }

    #[tokio::test]
    async fn key_check_accepts_setup_complete() {
        let url = serve_setup(Ok(r#"{"setupComplete": {}}"#)).await;
        assert_eq!(check_key_at(&url, "cle", "modele").await, Ok(()));
    }

    #[tokio::test]
    async fn key_check_reports_the_refusal() {
        let url = serve_setup(Err((1007, "API key not valid."))).await;
        assert_eq!(
            check_key_at(&url, "cle", "modele").await,
            Err("1007 API key not valid.".to_owned())
        );
    }

    /// Contre le vrai serveur, sans audio : une clé bidon est refusée.
    /// `cargo test -p voxbridge-gemini --lib -- --ignored fake_key`
    #[test]
    #[ignore = "accès réseau à Google"]
    fn fake_key_is_refused_by_google() {
        install_crypto_provider();
        let result = check_key("CLE-BIDON-POUR-TEST", "gemini-3.5-live-translate-preview");
        assert!(
            result.as_ref().is_err_and(|e| e.starts_with("1007 ")),
            "{result:?}"
        );
    }

    /// Contre le vrai serveur, sans audio, avec `GEMINI_API_KEY` (mise) :
    /// `mise exec -- cargo test -p voxbridge-gemini --lib -- --ignored real_key`
    #[test]
    #[ignore = "accès réseau à Google, clé réelle"]
    fn real_key_is_accepted_by_google() {
        install_crypto_provider();
        let key = std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY absente");
        assert_eq!(check_key(&key, "gemini-3.5-live-translate-preview"), Ok(()));
    }

    #[test]
    fn redact_masks_every_occurrence() {
        assert_eq!(redact("a?key=S3CR3T&b=S3CR3T", "S3CR3T"), "a?key=***&b=***");
        assert_eq!(redact("rien", ""), "rien");
    }
}
