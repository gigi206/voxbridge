//! Messages JSON de la Gemini Live API pour le modèle de traduction.
//!
//! Sources : <https://ai.google.dev/api/live> et
//! <https://ai.google.dev/gemini-api/docs/live-api/live-translate>.
//! Vérifié contre le serveur (spike S-a, 2026-10-14) : les configurations de
//! transcription vont à la racine de `setup`. Dans `generationConfig`, comme le
//! montre la page live-translate, le serveur ferme avec 1007 « Unknown name
//! inputAudioTranscription at setup.generation_config ».

use std::time::Duration;

use serde::{Deserialize, Serialize};
use voxbridge_core::pcm;

pub const WS_ENDPOINT: &str = concat!(
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.",
    api_version!(),
    ".GenerativeService.BidiGenerateContent"
);
pub const INPUT_MIME: &str = "audio/pcm;rate=16000";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupParams {
    /// Nom du modèle sans le préfixe `models/`.
    pub model: String,
    pub target_language_code: String,
    pub echo_target_language: bool,
    /// Demande des jetons de reprise de session (`sessionResumptionUpdate`).
    pub session_resumption: bool,
    /// Jeton d'une session précédente à reprendre.
    pub resume_handle: Option<String>,
    /// Compression du contexte par fenêtre glissante : sans elle, une session
    /// audio est limitée à 15 min, reprises comprises (documentation Live API).
    pub context_window_compression: Option<Compression>,
}

/// Réglages de la compression du contexte (fenêtre glissante).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Compression {
    /// Taille du contexte (jetons) qui déclenche la compression ; `None` :
    /// défaut du serveur, 80 % de la limite d'entrée du modèle. La fenêtre
    /// est ramenée à la moitié de ce seuil (défaut du serveur).
    pub trigger_tokens: Option<u64>,
}

/// Objet JSON vide `{}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClientSetup {
    setup: Setup,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Setup {
    model: String,
    generation_config: GenerationConfig,
    input_audio_transcription: Empty,
    output_audio_transcription: Empty,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_resumption: Option<SessionResumptionConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window_compression: Option<ContextWindowCompression>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextWindowCompression {
    #[serde(skip_serializing_if = "Option::is_none")]
    trigger_tokens: Option<u64>,
    sliding_window: Empty,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerationConfig {
    response_modalities: [&'static str; 1],
    translation_config: TranslationConfig,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TranslationConfig {
    target_language_code: String,
    echo_target_language: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionResumptionConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
}

/// Premier message à envoyer après l'ouverture du WebSocket.
pub fn setup_message(params: &SetupParams) -> String {
    let msg = ClientSetup {
        setup: Setup {
            model: format!("models/{}", params.model),
            generation_config: GenerationConfig {
                response_modalities: ["AUDIO"],
                translation_config: TranslationConfig {
                    target_language_code: params.target_language_code.clone(),
                    echo_target_language: params.echo_target_language,
                },
            },
            input_audio_transcription: Empty {},
            output_audio_transcription: Empty {},
            session_resumption: params.session_resumption.then(|| SessionResumptionConfig {
                handle: params.resume_handle.clone(),
            }),
            context_window_compression: params.context_window_compression.map(|c| {
                ContextWindowCompression {
                    trigger_tokens: c.trigger_tokens,
                    sliding_window: Empty {},
                }
            }),
        },
    };
    serde_json::to_string(&msg).expect("sérialisation d'une structure statique")
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClientRealtimeInput {
    realtime_input: RealtimeInput,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RealtimeInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    audio: Option<Blob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_stream_end: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Blob {
    data: String,
    mime_type: &'static str,
}

/// Bloc audio mono 16 kHz (f32) → message `realtimeInput`.
pub fn audio_message(samples_16k: &[f32]) -> String {
    let msg = ClientRealtimeInput {
        realtime_input: RealtimeInput {
            audio: Some(Blob {
                data: pcm::encode_pcm16le_base64(samples_16k),
                mime_type: INPUT_MIME,
            }),
            audio_stream_end: None,
        },
    };
    serde_json::to_string(&msg).expect("sérialisation d'une structure statique")
}

/// Signale une interruption du flux audio (micro coupé, silence prolongé).
pub fn audio_stream_end_message() -> String {
    let msg = ClientRealtimeInput {
        realtime_input: RealtimeInput {
            audio: None,
            audio_stream_end: Some(true),
        },
    };
    serde_json::to_string(&msg).expect("sérialisation d'une structure statique")
}

/// Message reçu du serveur. Les champs inconnus sont ignorés.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerMessage {
    pub setup_complete: Option<serde_json::Value>,
    pub server_content: Option<ServerContent>,
    /// Début ou fin de parole détectés par le serveur (transcription).
    pub voice_activity: Option<VoiceActivity>,
    pub go_away: Option<GoAway>,
    pub session_resumption_update: Option<SessionResumptionUpdate>,
    pub usage_metadata: Option<UsageMetadata>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerContent {
    pub model_turn: Option<Content>,
    pub input_transcription: Option<Transcription>,
    /// Texte provisoire de l'énoncé en cours (transcription), révisé au fil
    /// des messages.
    pub interim_input_transcription: Option<Transcription>,
    pub output_transcription: Option<Transcription>,
    #[serde(default)]
    pub turn_complete: bool,
    #[serde(default)]
    pub generation_complete: bool,
    #[serde(default)]
    pub interrupted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Content {
    #[serde(default)]
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub inline_data: Option<InlineData>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineData {
    pub data: String,
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcription {
    #[serde(default)]
    pub text: String,
    pub language_code: Option<String>,
}

/// `voiceActivity` : `{"type": "ACTIVITY_START", "audioOffset": "0.240s"}`,
/// décalage compté depuis le début de la session.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceActivity {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub audio_offset: Option<String>,
}

impl VoiceActivity {
    pub fn is_start(&self) -> bool {
        self.kind.as_deref() == Some("ACTIVITY_START")
    }

    pub fn is_end(&self) -> bool {
        self.kind.as_deref() == Some("ACTIVITY_END")
    }

    pub fn offset(&self) -> Option<Duration> {
        self.audio_offset.as_deref().and_then(parse_proto_duration)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoAway {
    /// Durée protobuf JSON, ex. `"50s"` ou `"49.5s"`.
    pub time_left: Option<String>,
}

impl GoAway {
    pub fn time_left(&self) -> Option<Duration> {
        self.time_left.as_deref().and_then(parse_proto_duration)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResumptionUpdate {
    pub new_handle: Option<String>,
    #[serde(default)]
    pub resumable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageMetadata {
    pub prompt_token_count: Option<u64>,
    pub response_token_count: Option<u64>,
    pub total_token_count: Option<u64>,
}

impl ServerMessage {
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Blocs audio (base64 PCM16 24 kHz) contenus dans ce message.
    pub fn audio_chunks(&self) -> impl Iterator<Item = &InlineData> {
        self.server_content
            .iter()
            .filter_map(|c| c.model_turn.as_ref())
            .flat_map(|t| &t.parts)
            .filter_map(|p| p.inline_data.as_ref())
            .filter(|d| {
                d.mime_type
                    .as_deref()
                    .is_none_or(|m| m.starts_with("audio/pcm"))
            })
    }
}

/// Analyse une durée protobuf JSON (`"12s"`, `"0.5s"`).
pub fn parse_proto_duration(s: &str) -> Option<Duration> {
    let secs: f64 = s.strip_suffix('s')?.parse().ok()?;
    // Négatif, infini ou au-delà de `Duration::MAX` : `None`, sans panique.
    Duration::try_from_secs_f64(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn params() -> SetupParams {
        SetupParams {
            model: "gemini-3.5-live-translate-preview".into(),
            target_language_code: "fr".into(),
            echo_target_language: false,
            session_resumption: true,
            resume_handle: None,
            context_window_compression: None,
        }
    }

    fn as_value(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn transcription_messages_from_the_live_service() {
        // Messages réels de `gemini-3.5-transcribe-live` (spike S-h, 2026-10-16).
        let start = ServerMessage::parse(
            r#"{"serverContent": {}, "voiceActivity": {"type": "ACTIVITY_START", "audioOffset": "0.240s"}}"#,
        )
        .unwrap();
        let activity = start.voice_activity.unwrap();
        assert!(activity.is_start() && !activity.is_end());
        assert_eq!(activity.offset(), Some(Duration::from_millis(240)));

        let end = ServerMessage::parse(
            r#"{"serverContent": {}, "voiceActivity": {"type": "ACTIVITY_END", "audioOffset": "18.330062500s"}}"#,
        )
        .unwrap()
        .voice_activity
        .unwrap();
        assert!(end.is_end());
        assert_eq!(end.offset().unwrap().as_millis(), 18_330);

        let interim = ServerMessage::parse(
            r#"{"serverContent": {"interimInputTranscription": {"text": "va troubler la"}}}"#,
        )
        .unwrap();
        assert_eq!(
            interim
                .server_content
                .unwrap()
                .interim_input_transcription
                .unwrap()
                .text,
            "va troubler la"
        );

        let done = ServerMessage::parse(r#"{"serverContent": {"generationComplete": true}}"#)
            .unwrap()
            .server_content
            .unwrap();
        assert!(done.generation_complete && !done.turn_complete);
    }

    #[test]
    fn setup_message_accepted_by_server() {
        assert_eq!(
            as_value(&setup_message(&params())),
            json!({"setup": {
                "model": "models/gemini-3.5-live-translate-preview",
                "generationConfig": {
                    "responseModalities": ["AUDIO"],
                    "translationConfig": {"targetLanguageCode": "fr", "echoTargetLanguage": false}
                },
                "inputAudioTranscription": {},
                "outputAudioTranscription": {},
                "sessionResumption": {}
            }})
        );
    }

    #[test]
    fn setup_with_echo_and_resume_handle() {
        let p = SetupParams {
            echo_target_language: true,
            target_language_code: "en".into(),
            resume_handle: Some("abc".into()),
            ..params()
        };
        let v = as_value(&setup_message(&p));
        assert_eq!(
            v["setup"]["generationConfig"]["translationConfig"],
            json!({"targetLanguageCode": "en", "echoTargetLanguage": true})
        );
        assert_eq!(v["setup"]["sessionResumption"], json!({"handle": "abc"}));
        assert!(v["setup"].get("contextWindowCompression").is_none());
    }

    #[test]
    fn setup_with_context_window_compression() {
        let p = SetupParams {
            context_window_compression: Some(Compression::default()),
            ..params()
        };
        let v = as_value(&setup_message(&p));
        assert_eq!(
            v["setup"]["contextWindowCompression"],
            json!({"slidingWindow": {}})
        );
        let p = SetupParams {
            context_window_compression: Some(Compression {
                trigger_tokens: Some(2_000),
            }),
            ..params()
        };
        let v = as_value(&setup_message(&p));
        assert_eq!(
            v["setup"]["contextWindowCompression"],
            json!({"triggerTokens": 2000, "slidingWindow": {}})
        );
    }

    #[test]
    fn setup_without_session_resumption() {
        let p = SetupParams {
            session_resumption: false,
            ..params()
        };
        let v = as_value(&setup_message(&p));
        assert!(v["setup"].get("sessionResumption").is_none());
    }

    #[test]
    fn audio_message_roundtrip() {
        let samples = [0.0, 0.5, -0.5];
        let v = as_value(&audio_message(&samples));
        assert_eq!(
            v["realtimeInput"]["audio"]["mimeType"],
            "audio/pcm;rate=16000"
        );
        let decoded =
            pcm::decode_pcm16le_base64(v["realtimeInput"]["audio"]["data"].as_str().unwrap())
                .unwrap();
        assert_eq!(decoded, vec![0.0, 0.5, -0.5]);
        assert!(v["realtimeInput"].get("audioStreamEnd").is_none());
    }

    #[test]
    fn audio_stream_end() {
        assert_eq!(
            as_value(&audio_stream_end_message()),
            json!({"realtimeInput": {"audioStreamEnd": true}})
        );
    }

    #[test]
    fn parse_setup_complete() {
        let m = ServerMessage::parse(r#"{"setupComplete": {}}"#).unwrap();
        assert!(m.setup_complete.is_some());
        assert!(m.server_content.is_none());
    }

    #[test]
    fn parse_audio_and_transcriptions() {
        let json = r#"{"serverContent": {
            "modelTurn": {"parts": [
                {"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AEA="}},
                {"inlineData": {"mimeType": "image/png", "data": "xx"}}
            ]},
            "inputTranscription": {"text": "hello", "languageCode": "en"},
            "outputTranscription": {"text": "bonjour", "languageCode": "fr"},
            "turnComplete": true
        }}"#;
        let m = ServerMessage::parse(json).unwrap();
        let chunks: Vec<_> = m.audio_chunks().collect();
        assert_eq!(chunks.len(), 1);
        assert_eq!(
            pcm::decode_pcm16le_base64(&chunks[0].data).unwrap(),
            vec![0.5]
        );
        let c = m.server_content.unwrap();
        assert_eq!(
            c.input_transcription.unwrap().language_code.as_deref(),
            Some("en")
        );
        assert_eq!(c.output_transcription.unwrap().text, "bonjour");
        assert!(c.turn_complete);
        assert!(!c.interrupted);
    }

    #[test]
    fn parse_go_away_resumption_and_usage() {
        let m = ServerMessage::parse(r#"{"goAway": {"timeLeft": "49.5s"}}"#).unwrap();
        assert_eq!(
            m.go_away.unwrap().time_left(),
            Some(Duration::from_millis(49_500))
        );

        let m = ServerMessage::parse(
            r#"{"sessionResumptionUpdate": {"newHandle": "h1", "resumable": true}}"#,
        )
        .unwrap();
        let u = m.session_resumption_update.unwrap();
        assert_eq!((u.new_handle.as_deref(), u.resumable), (Some("h1"), true));

        let m = ServerMessage::parse(r#"{"usageMetadata": {"promptTokenCount": 25, "responseTokenCount": 50, "totalTokenCount": 75}}"#)
            .unwrap();
        assert_eq!(m.usage_metadata.unwrap().total_token_count, Some(75));
    }

    #[test]
    fn unknown_fields_are_tolerated() {
        let m = ServerMessage::parse(
            r#"{"futureField": 1, "serverContent": {"newThing": true, "turnComplete": true}}"#,
        )
        .unwrap();
        assert!(m.server_content.unwrap().turn_complete);
    }

    #[test]
    fn proto_durations() {
        assert_eq!(parse_proto_duration("50s"), Some(Duration::from_secs(50)));
        assert_eq!(
            parse_proto_duration("0.25s"),
            Some(Duration::from_millis(250))
        );
        assert_eq!(parse_proto_duration("50"), None);
        assert_eq!(parse_proto_duration("-1s"), None);
        assert_eq!(parse_proto_duration("abcs"), None);
        assert_eq!(parse_proto_duration("99999999999999999999s"), None);
        assert_eq!(parse_proto_duration("infs"), None);
    }
}
