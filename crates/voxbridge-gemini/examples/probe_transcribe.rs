//! Sonde temporaire : messages bruts de la transcription Gemini en direct
//! (mode sous-titres) sur un WAV 16 kHz mono envoyé au rythme réel, suivi de
//! silence. La clé est lue dans `GEMINI_API_KEY` et n'est jamais affichée.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;
use voxbridge_gemini::protocol;
use voxbridge_gemini::session;
use voxbridge_gemini::stt::{self, Mode, TranscribeConfig};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    session::install_crypto_provider();
    let mut args = std::env::args().skip(1);
    let wav = args.next().context("WAV")?;
    let lang = args.next().unwrap_or_else(|| "en-US".into());
    let extra = args.next(); // JSON fusionné dans le setup (facultatif, « - » : rien)
    // Découpage manuel : « longueur:écart » en secondes (ex. 5:0) ; détection
    // du serveur désactivée, activityStart/End envoyés par la sonde.
    let manual: Option<(f64, f64)> = args.next().map(|m| {
        let (a, b) = m.split_once(':').expect("longueur:écart");
        (a.parse().expect("longueur"), b.parse().expect("écart"))
    });
    let key = std::env::var("GEMINI_API_KEY").context("GEMINI_API_KEY absente")?;
    let mut r = hound::WavReader::open(&wav)?;
    let spec = r.spec();
    anyhow::ensure!(
        spec.sample_rate == 16_000 && spec.channels == 1,
        "WAV attendu : 16 kHz mono ({spec:?})"
    );
    let samples: Vec<f32> = r
        .samples::<i16>()
        .map(|s| s.map(|v| f32::from(v) / 32768.0))
        .collect::<Result<_, _>>()?;
    let config = TranscribeConfig {
        model: "gemini-3.5-transcribe-live".into(),
        languages: if lang == "auto" { vec![] } else { vec![lang] },
        smart: false,
        vocabulary: Vec::new(),
    };
    let mut setup: Value = serde_json::from_str(&stt::setup_message(&config, Mode::Subtitles))?;
    if manual.is_some() {
        setup["setup"]["realtimeInputConfig"] =
            serde_json::json!({"automaticActivityDetection": {"disabled": true}});
    }
    if let Some(extra) = extra.filter(|e| e != "-") {
        let extra: Value = serde_json::from_str(&extra)?;
        for (k, v) in extra.as_object().context("objet")? {
            setup["setup"][k] = v.clone();
        }
    }
    println!("setup : {setup}");
    let ws = session::connect(&key).await?;
    let (mut tx, mut rx) = ws.split();
    tx.send(Message::text(setup.to_string())).await?;
    // Le son ne part qu'après le setupComplete (comme GeminiStt).
    let first = rx.next().await.context("connexion fermée")??;
    println!("premier message : {first:?}");
    let t0 = Instant::now();
    let total = samples.len() / 1600 + 50;
    let audio_blocks = samples.len().div_ceil(1600);
    let complete = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let complete_tx = complete.clone();
    let sender = tokio::spawn(async move {
        use std::sync::atomic::Ordering;
        // Mode « attente » (écart < 0) : blocs gardés entre activityEnd et le
        // generationComplete, envoyés après le nouvel activityStart.
        let mut held: Vec<usize> = Vec::new();
        let activity = |start: bool| {
            let key = if start {
                "activityStart"
            } else {
                "activityEnd"
            };
            serde_json::json!({"realtimeInput": {key: {}}}).to_string()
        };
        let mut open = false;
        let mut next_cut = manual.map(|(len, _)| len);
        let mut restart_at: Option<f64> = None;
        for k in 0..total {
            let t = k as f64 / 10.0;
            tokio::time::sleep_until((t0 + Duration::from_millis(100 * k as u64)).into()).await;
            if let Some((len, gap)) = manual {
                if k == 0 {
                    let _ = tx.send(Message::text(activity(true))).await;
                    open = true;
                    println!("[{t:6.2}] >> activityStart");
                }
                if open && (next_cut.is_some_and(|c| t >= c) || k == audio_blocks) {
                    complete.store(false, Ordering::Relaxed);
                    let _ = tx.send(Message::text(activity(false))).await;
                    open = false;
                    println!("[{t:6.2}] >> activityEnd");
                    if k < audio_blocks {
                        restart_at = Some(if gap < 0.0 { f64::MAX } else { t + gap });
                        next_cut = Some(t + gap.max(0.0) + len);
                    }
                }
                let waited = gap < 0.0 && restart_at.is_some() && complete.load(Ordering::Relaxed);
                if !open && (waited || restart_at.is_some_and(|r| t >= r)) {
                    let _ = tx.send(Message::text(activity(true))).await;
                    open = true;
                    restart_at = None;
                    println!("[{t:6.2}] >> activityStart (+{} blocs gardés)", held.len());
                    for h in held.drain(..) {
                        let block: Vec<f32> = samples
                            .get(h * 1600..((h + 1) * 1600).min(samples.len()))
                            .map_or(vec![0.0; 1600], |b| b.to_vec());
                        let _ = tx
                            .send(Message::text(protocol::audio_message(&block)))
                            .await;
                    }
                    if let Some(c) = next_cut.as_mut() {
                        *c = t + len;
                    }
                }
                if !open && gap < 0.0 && restart_at.is_some() {
                    held.push(k);
                    continue;
                }
            }
            let block: Vec<f32> = samples
                .get(k * 1600..((k + 1) * 1600).min(samples.len()))
                .map_or(vec![0.0; 1600], |b| {
                    if b.is_empty() {
                        vec![0.0; 1600]
                    } else {
                        b.to_vec()
                    }
                });
            if let Err(e) = tx
                .send(Message::text(protocol::audio_message(&block)))
                .await
            {
                eprintln!("envoi interrompu au bloc {k} : {e}");
                break;
            }
            if k % 50 == 0 {
                let peak = block.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                eprintln!("bloc {k} envoyé (crête {peak:.3})");
            }
        }
    });
    let end = t0 + Duration::from_millis(100 * total as u64 + 1000);
    while let Ok(Some(msg)) =
        tokio::time::timeout(end.saturating_duration_since(Instant::now()), rx.next()).await
    {
        let t = t0.elapsed().as_secs_f64();
        let text = match msg {
            Ok(Message::Text(s)) => s.to_string(),
            Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).into_owned(),
            Ok(Message::Close(f)) => {
                println!("[{t:6.2}] fermeture {f:?}");
                break;
            }
            Ok(_) => continue,
            Err(e) => {
                println!("[{t:6.2}] erreur {}", session::redact(&e.to_string(), &key));
                break;
            }
        };
        if text.contains("generationComplete") {
            complete_tx.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let compact = serde_json::from_str::<Value>(&text).map_or(text.clone(), |v| v.to_string());
        let line: String = compact.chars().take(300).collect();
        println!("[{t:6.2}] {line}");
    }
    sender.abort();
    Ok(())
}
