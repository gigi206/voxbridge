//! Écoute et voix d'un service compatible OpenAI (essai S-n du 2026-12-19,
//! sur OpenRouter) :
//! - écoute : `POST <adresse>/audio/transcriptions`, multipart (`file` en WAV
//!   16 bits mono, `model`, `language` en deux lettres, absente pour
//!   « auto » : Cohere hébergé refuse `fr-FR`) → `{"text": …}` ;
//! - voix : `POST <adresse>/audio/speech`, JSON (`model`, `input`, `voice`,
//!   `response_format: "pcm"` : le WAV est refusé par les quatre fournisseurs
//!   essayés) → PCM 16 bits petit-boutien, fréquence dans `Content-Type`
//!   (`audio/pcm;rate=24000;channels=1`), 24 kHz si elle n'y est pas.
//!
//! Requêtes par le client commun des services ([`super::http`]). La voix
//! arrive au fil de l'eau : seul un silence la fait échouer, pas sa longueur.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::json;
use voxbridge_core::config::TriageProtocol;

use voxbridge_media::SAMPLE_RATES;

use crate::i18n::tr;
use crate::services::http::{Answer, Client, Failure, no_answer_within, unreadable};

/// Fréquence de la voix quand le service ne la donne pas (celle d'OpenAI).
pub const DEFAULT_SPEECH_RATE: u32 = 24_000;

/// Requête d'écoute entière, hors envoi : un énoncé de dictée est transcrit
/// en 1 à 2 s, 160 s de parole en 1,9 s (essais S-n) ; au-delà, le relais
/// prend la main.
const LISTEN_TIMEOUT: Duration = Duration::from_secs(20);
/// Débit montant le plus lent prévu (1 Mbit/s) : l'envoi d'un long énoncé
/// (5 min : 9,6 Mo) s'ajoute au délai de l'écoute.
const SLOW_UPLINK_BYTES_PER_S: f64 = 125_000.0;
/// Voix : au plus ce temps sans rien recevoir (un morceau de lecture arrive
/// d'ordinaire bien plus vite qu'il ne se lit : 20 s d'audio en 1,4 s au
/// plus, essai S-n).
const SPEAK_SILENCE: Duration = Duration::from_secs(60);
/// Voix : borne de la requête entière, pour que son fil finisse toujours.
const SPEAK_CAP: Duration = Duration::from_secs(900);
/// Délai entre deux regards sur l'annulation.
const CANCEL_CHECK: Duration = Duration::from_millis(100);
/// Audio lu par bloc pendant la réception de la voix (0,1 s à 24 kHz).
const SPEECH_BLOCK_BYTES: usize = 4_800;

/// Service d'écoute et de voix au format OpenAI, avec sa clé.
pub struct AudioService {
    base: String,
    listen: Client,
    /// Partagé avec le fil qui reçoit la voix.
    speak: Arc<Client>,
    silence: Duration,
}

/// Ce que le fil de réception de la voix transmet.
enum Received {
    /// Type de la réponse, avant ses blocs.
    Head(String),
    Block(Vec<u8>),
    /// Tout est là (un canal fermé sans ce message : une panne).
    End,
    Failed(Failure),
}

impl AudioService {
    /// `key` : vide pour un service déclaré sans clé. Un service dont la clé
    /// manque ne se construit pas : rien ne doit lui partir
    /// ([`crate::secrets::sending_key`]).
    pub fn new(base_url: &str, key: String) -> Self {
        Self {
            base: base_url.trim().trim_end_matches('/').to_owned(),
            listen: Client::new(TriageProtocol::Chat, Some(key.clone()), LISTEN_TIMEOUT),
            speak: Arc::new(Client::new(TriageProtocol::Chat, Some(key), SPEAK_CAP)),
            silence: SPEAK_SILENCE,
        }
    }

    /// Essais : un silence toléré plus court.
    #[cfg(test)]
    fn with_silence(mut self, silence: Duration) -> Self {
        self.silence = silence;
        self
    }

    /// Texte de `samples` (mono, `rate` Hz) ; `lang` : code à deux lettres,
    /// aucun pour laisser le service reconnaître la langue.
    pub fn transcribe(
        &self,
        model: &str,
        lang: Option<&str>,
        samples: &[f32],
        rate: u32,
    ) -> Result<String, Failure> {
        let mut fields = vec![("model", model.trim())];
        if let Some(lang) = lang.map(str::trim).filter(|l| !l.is_empty()) {
            fields.push(("language", lang));
        }
        let boundary = boundary();
        let body = multipart(&boundary, &fields, &wav(samples, rate));
        let answer = self
            .listen
            .post_within(
                &format!("{}/audio/transcriptions", self.base),
                &format!("multipart/form-data; boundary={boundary}"),
                &body,
                listen_timeout(body.len()),
            )?
            .json()?;
        answer["text"]
            .as_str()
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            .ok_or_else(unreadable)
    }

    /// Voix de `text` : `on_audio` reçoit l'audio par blocs à mesure qu'il
    /// arrive (mono, avec sa fréquence) ; rend faux pour arrêter. `cancel`
    /// est vu même pendant que le service se tait.
    pub fn speak(
        &self,
        model: &str,
        voice: &str,
        text: &str,
        cancel: &AtomicBool,
        mut on_audio: impl FnMut(u32, &[f32]) -> bool,
    ) -> Result<(), Failure> {
        let body = json!({
            "model": model.trim(),
            "input": text,
            "voice": voice.trim(),
            "response_format": "pcm",
        });
        let url = format!("{}/audio/speech", self.base);
        let body = body.to_string();
        let (tx, rx) = mpsc::channel();
        let client = self.speak.clone();
        std::thread::Builder::new()
            .name("voix-service".into())
            .spawn(move || receive(&client, &url, body.as_bytes(), &tx))
            .map_err(|e| Failure::Other(e.to_string()))?;
        let mut pcm = None;
        let mut heard = Instant::now();
        while !cancel.load(Ordering::Relaxed) {
            let received = match rx.recv_timeout(CANCEL_CHECK) {
                Ok(received) => received,
                Err(RecvTimeoutError::Timeout) if heard.elapsed() < self.silence => continue,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Failure::Other(no_answer_within(self.silence)));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(unreadable()),
            };
            heard = Instant::now();
            match received {
                Received::Head(kind) => pcm = Some(PcmReader::new(PcmFormat::of(&kind)?)),
                Received::Block(bytes) => {
                    let pcm = pcm.as_mut().ok_or_else(unreadable)?;
                    let (rate, samples) = pcm.push(&bytes)?;
                    if !samples.is_empty() && !on_audio(rate, &samples) {
                        break;
                    }
                }
                Received::End => break,
                Received::Failed(why) => return Err(why),
            }
        }
        Ok(())
    }
}

/// Fil de la voix : la requête, puis la réponse bloc par bloc, tant que
/// quelqu'un écoute.
fn receive(client: &Client, url: &str, body: &[u8], out: &mpsc::Sender<Received>) {
    let mut answer: Answer = match client.post(url, "application/json", body) {
        Ok(answer) => answer,
        Err(why) => {
            let _ = out.send(Received::Failed(why));
            return;
        }
    };
    if out
        .send(Received::Head(answer.content_type.clone()))
        .is_err()
    {
        return;
    }
    let mut buf = vec![0u8; SPEECH_BLOCK_BYTES];
    loop {
        let next = match answer.read(&mut buf) {
            Ok(0) => Received::End,
            Ok(n) => Received::Block(buf[..n].to_vec()),
            Err(why) => Received::Failed(why),
        };
        let last = !matches!(next, Received::Block(_));
        if out.send(next).is_err() || last {
            return;
        }
    }
}

/// Délai d'une écoute qui envoie `bytes` : celui de la réponse, plus
/// l'envoi à débit lent.
fn listen_timeout(bytes: usize) -> Duration {
    LISTEN_TIMEOUT + Duration::from_secs_f64(bytes as f64 / SLOW_UPLINK_BYTES_PER_S)
}

/// Forme de l'audio reçu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PcmFormat {
    /// PCM brut 16 bits petit-boutien.
    Raw { rate: u32, channels: u16 },
    /// WAV : l'en-tête dit la forme (un service qui ignore `pcm`).
    Wav,
}

impl PcmFormat {
    fn of(content_type: &str) -> Result<Self, Failure> {
        let mut parts = content_type.split(';').map(str::trim);
        let kind = parts.next().unwrap_or_default();
        let param = |name: &str| {
            content_type
                .split(';')
                .filter_map(|p| p.trim().split_once('='))
                .find(|(k, _)| k.trim() == name)
                .and_then(|(_, v)| v.trim().parse().ok())
        };
        match kind {
            "audio/wav" | "audio/x-wav" | "audio/wave" => Ok(Self::Wav),
            // Sans type, OpenAI et OpenRouter envoient du PCM quand on le
            // demande.
            "" | "audio/pcm" | "audio/l16" | "application/octet-stream" => Ok(Self::Raw {
                rate: param("rate").unwrap_or(DEFAULT_SPEECH_RATE),
                channels: u16::try_from(param("channels").unwrap_or(1)).unwrap_or(1),
            }),
            other => Err(Failure::Other(tr!(
                "services_audio.unsupported_audio_format"
            ))),
        }
    }
}

/// Convertit le PCM reçu par morceaux (un échantillon peut être coupé en
/// deux entre deux lectures ; l'en-tête WAV aussi).
struct PcmReader {
    format: Option<(u32, u16)>,
    /// En attente d'un en-tête WAV complet.
    header: Option<Vec<u8>>,
    /// Octets d'une trame pas encore complète.
    rest: Vec<u8>,
}

impl PcmReader {
    fn new(format: PcmFormat) -> Self {
        match format {
            PcmFormat::Raw { rate, channels } => Self {
                format: Some((rate, channels)),
                header: None,
                rest: Vec::new(),
            },
            PcmFormat::Wav => Self {
                format: None,
                header: Some(Vec::new()),
                rest: Vec::new(),
            },
        }
    }

    /// Échantillons mono complets de `bytes` (avec ce qui restait).
    fn push(&mut self, bytes: &[u8]) -> Result<(u32, Vec<f32>), Failure> {
        let mut data: Vec<u8> = std::mem::take(&mut self.rest);
        if let Some(mut header) = self.header.take() {
            header.extend_from_slice(bytes);
            match wav_header(&header)? {
                Some((rate, channels, start)) => {
                    self.format = Some((rate, channels));
                    data.extend_from_slice(&header[start..]);
                }
                None => {
                    self.header = Some(header);
                    return Ok((DEFAULT_SPEECH_RATE, Vec::new()));
                }
            }
        } else {
            data.extend_from_slice(bytes);
        }
        let (rate, channels) = self.format.unwrap_or((DEFAULT_SPEECH_RATE, 1));
        if channels == 0 {
            return Err(unreadable());
        }
        if !SAMPLE_RATES.contains(&rate) {
            return Err(Failure::Other(tr!("common.impossible_sample_rate")));
        }
        let frame = 2 * usize::from(channels);
        let whole = data.len() / frame * frame;
        self.rest = data[whole..].to_vec();
        let samples = data[..whole]
            .chunks_exact(frame)
            .map(|f| {
                let sum: f32 = f
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&s| f32::from(i16::from_le_bytes(s)) / 32_768.0)
                    .sum();
                sum / f32::from(channels)
            })
            .collect();
        Ok((rate, samples))
    }
}

/// En-tête WAV PCM 16 bits : fréquence, voies, début des données ; `None`
/// s'il n'est pas encore entier.
fn wav_header(bytes: &[u8]) -> Result<Option<(u32, u16, usize)>, Failure> {
    let bad = || Failure::Other(tr!("services_audio.unreadable_wav_received_16_bit_pcm").into());
    if bytes.len() < 12 {
        return Ok(None);
    }
    if &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad());
    }
    let mut at = 12;
    let mut format = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().expect("4 octets"));
        let body = at + 8;
        if id == b"data" {
            let (rate, channels) = format.ok_or_else(bad)?;
            return Ok(Some((rate, channels, body)));
        }
        let end = body + size as usize;
        if end > bytes.len() {
            return Ok(None);
        }
        if id == b"fmt " {
            let f = &bytes[body..end];
            if f.len() < 16 || u16::from_le_bytes([f[0], f[1]]) != 1 || f[14] != 16 {
                return Err(bad());
            }
            format = Some((
                u32::from_le_bytes(f[4..8].try_into().expect("4 octets")),
                u16::from_le_bytes([f[2], f[3]]),
            ));
        }
        at = end + (size as usize & 1);
    }
    Ok(None)
}

/// WAV PCM 16 bits mono.
fn wav(samples: &[f32], rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Séparateur du multipart, propre à chaque envoi (heure et processus) : trop
/// long pour se trouver par hasard dans l'audio.
fn boundary() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("----voix{:032x}{:08x}", nanos, std::process::id())
}

fn multipart(boundary: &str, fields: &[(&str, &str)], wav: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(wav.len() + 512);
    for (name, value) in fields {
        out.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    out.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(wav);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::http::testing::{http, serve};
    use serde_json::Value;

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    /// Un appui court garde à peu près le délai de base ; 5 min de parole
    /// (9,6 Mo) ont le temps de partir à 1 Mbit/s.
    #[test]
    fn a_long_take_gets_time_to_be_sent() {
        let short = listen_timeout(wav(&[0.0; 16_000 * 5], 16_000).len());
        assert!(short < LISTEN_TIMEOUT + Duration::from_secs(2), "{short:?}");
        let long = listen_timeout(wav(&[0.0; 16_000 * 300], 16_000).len());
        assert!(long > LISTEN_TIMEOUT + Duration::from_secs(76), "{long:?}");
    }

    /// Voix reçue : mono, à `rate`.
    #[derive(Debug)]
    struct Speech {
        rate: u32,
        samples: Vec<f32>,
    }

    /// Toute la voix de `text` d'un coup.
    fn speak_all(
        service: &AudioService,
        model: &str,
        voice: &str,
        text: &str,
    ) -> Result<Speech, Failure> {
        let mut speech = Speech {
            rate: DEFAULT_SPEECH_RATE,
            samples: Vec::new(),
        };
        service.speak(model, voice, text, &AtomicBool::new(false), |rate, s| {
            speech.rate = rate;
            speech.samples.extend_from_slice(s);
            true
        })?;
        Ok(speech)
    }

    #[test]
    fn transcription_sends_wav_model_and_short_language() {
        let (url, received) = serve(vec![http(
            "200 OK",
            "content-type: application/json\r\n",
            br#"{"text":" Bonjour,  tout le monde. ","usage":{"seconds":1.2}}"#,
        )]);
        let service = AudioService::new(&url, "sk-secret".into());
        let text = service
            .transcribe("cohere/transcribe-2", Some("fr"), &[0.0, 0.5, -0.5], 16_000)
            .unwrap();
        assert_eq!(text, "Bonjour, tout le monde.");
        let r = received.recv().unwrap();
        assert!(
            r.head.starts_with("POST /v1/audio/transcriptions "),
            "{}",
            r.head
        );
        assert!(r.head.contains("authorization: Bearer sk-secret"));
        assert!(!r.head.to_lowercase().contains("voxbridge"));
        let body = String::from_utf8_lossy(&r.body);
        assert!(body.contains("name=\"model\"\r\n\r\ncohere/transcribe-2\r\n"));
        assert!(body.contains("name=\"language\"\r\n\r\nfr\r\n"));
        let at = r.body.windows(4).position(|w| w == b"RIFF").unwrap();
        let wav = &r.body[at..];
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(&wav[44..50], &[0, 0, 0x00, 0x40, 0x00, 0xc0]);
    }

    #[test]
    fn transcription_without_language_lets_the_service_guess() {
        let (url, received) = serve(vec![http("200 OK", "", br#"{"text":"hello"}"#)]);
        let service = AudioService::new(&url, String::new());
        assert_eq!(
            service.transcribe("m", None, &[0.0], 16_000).unwrap(),
            "hello"
        );
        let r = received.recv().unwrap();
        assert!(!String::from_utf8_lossy(&r.body).contains("name=\"language\""));
        assert!(!r.head.to_lowercase().contains("authorization"));
    }

    #[test]
    fn speech_asks_for_pcm_and_reads_the_rate_from_the_content_type() {
        let (url, received) = serve(vec![http(
            "200 OK",
            "content-type: audio/pcm;rate=22050;channels=1\r\n",
            pcm(&[0, 16_384, -16_384]),
        )]);
        let speech = speak_all(
            &AudioService::new(&url, "k".into()),
            "hexgrad/kokoro-82m",
            "ff_siwis",
            "Bonjour.",
        )
        .unwrap();
        assert_eq!(speech.rate, 22_050);
        assert_eq!(speech.samples, vec![0.0, 0.5, -0.5]);
        let r = received.recv().unwrap();
        assert!(r.head.starts_with("POST /v1/audio/speech "), "{}", r.head);
        let sent: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(
            sent,
            json!({"model": "hexgrad/kokoro-82m", "input": "Bonjour.",
                   "voice": "ff_siwis", "response_format": "pcm"})
        );
    }

    #[test]
    fn speech_without_rate_is_24_khz_and_stereo_is_mixed_down() {
        let (url, _r) = serve(vec![http(
            "200 OK",
            "content-type: audio/pcm;channels=2\r\n",
            pcm(&[16_384, 0, -16_384, -16_384]),
        )]);
        let speech = speak_all(&AudioService::new(&url, String::new()), "m", "v", "x").unwrap();
        assert_eq!(speech.rate, DEFAULT_SPEECH_RATE);
        assert_eq!(speech.samples, vec![0.25, -0.5]);
    }

    #[test]
    fn speech_in_wav_is_read_from_its_header() {
        let mut body = wav(&[0.5, -0.5], 16_000);
        body[24..28].copy_from_slice(&44_100u32.to_le_bytes());
        let (url, _r) = serve(vec![http("200 OK", "content-type: audio/wav\r\n", &body)]);
        let speech = speak_all(&AudioService::new(&url, String::new()), "m", "v", "x").unwrap();
        assert_eq!(speech.rate, 44_100);
        assert_eq!(speech.samples.len(), 2);
    }

    #[test]
    fn speech_with_an_impossible_rate_is_refused() {
        for kind in ["audio/pcm;rate=0", "audio/pcm;rate=4000000000"] {
            let (url, _r) = serve(vec![http(
                "200 OK",
                &format!("content-type: {kind}\r\n"),
                pcm(&[1, 2]),
            )]);
            let e = speak_all(&AudioService::new(&url, String::new()), "m", "v", "x").unwrap_err();
            assert!(e.to_string().contains(" Hz"), "{kind}: {e}");
        }
    }

    #[test]
    fn speech_in_mp3_is_refused_with_its_type() {
        let (url, _r) = serve(vec![http("200 OK", "content-type: audio/mpeg\r\n", b"ID3")]);
        let e = speak_all(&AudioService::new(&url, String::new()), "m", "v", "x").unwrap_err();
        assert!(e.to_string().contains("audio/mpeg"), "{e}");
    }

    /// Faux service qui envoie `blocks` blocs de deux octets espacés de
    /// `every`, puis se tait `then` avant de fermer.
    fn trickle(blocks: usize, every: Duration, then: Duration) -> String {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = [0u8; 1024];
            let _ = stream.read(&mut head);
            let length = 2 * blocks + usize::from(!then.is_zero());
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: audio/pcm\r\ncontent-length: {length}\r\n\r\n"
            );
            for _ in 0..blocks {
                std::thread::sleep(every);
                let _ = stream.write_all(&[0, 64]);
            }
            std::thread::sleep(then);
        });
        url
    }

    /// Un service lent mais qui envoie va au bout, même au-delà du silence
    /// toléré ; un service qui se tait échoue ; l'arrêt ne l'attend pas.
    #[test]
    fn only_silence_fails_a_voice_and_stop_never_waits_for_it() {
        let quiet = Duration::from_millis(500);
        let service = |url: &str| AudioService::new(url, String::new()).with_silence(quiet);
        let url = trickle(6, Duration::from_millis(150), Duration::ZERO);
        let started = Instant::now();
        let speech = speak_all(&service(&url), "m", "v", "x").unwrap();
        assert_eq!(speech.samples.len(), 6);
        assert!(started.elapsed() > quiet);

        let url = trickle(1, Duration::ZERO, Duration::from_secs(5));
        let started = Instant::now();
        let e = speak_all(&service(&url), "m", "v", "x").unwrap_err();
        assert!(e.to_string().starts_with("pas de réponse en 0,5 s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(2));

        let url = trickle(1, Duration::ZERO, Duration::from_secs(5));
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        AudioService::new(&url, String::new())
            .speak("m", "v", "x", &cancel, |_, _| true)
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn pcm_cut_in_the_middle_of_a_sample_is_kept_for_the_next_block() {
        let mut reader = PcmReader::new(PcmFormat::Raw {
            rate: 24_000,
            channels: 1,
        });
        let bytes = pcm(&[16_384, -16_384]);
        assert_eq!(reader.push(&bytes[..3]).unwrap().1, vec![0.5]);
        assert_eq!(reader.push(&bytes[3..]).unwrap().1, vec![-0.5]);
        let mut wav_reader = PcmReader::new(PcmFormat::Wav);
        let file = wav(&[0.5], 16_000);
        assert!(wav_reader.push(&file[..20]).unwrap().1.is_empty());
        let (rate, samples) = wav_reader.push(&file[20..]).unwrap();
        assert_eq!((rate, samples.len()), (16_000, 1));
    }
}
