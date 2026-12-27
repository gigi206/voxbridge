//! Spike S-a : valide le protocole réel de `gemini-3.5-live-translate-preview`.
//!
//! Envoie un WAV (mono 16 kHz) en temps réel par blocs de 100 ms, écrit la
//! traduction dans un WAV 24 kHz et affiche un rapport : setup accepté,
//! reprise de session, latences, transcriptions, usage, goAway…
//!
//! Exemple : `mise run spike-gemini -- --input samples/en.wav --target fr`
//! La clé est lue dans `GEMINI_API_KEY` et n'est jamais affichée.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;
use voxbridge_core::pcm;
use voxbridge_core::vad::{Vad, VadConfig, rms_dbfs};
use voxbridge_gemini::protocol::{self, ServerMessage, SetupParams};
use voxbridge_gemini::session::{self, WsStream};

const INPUT_RATE: u32 = 16_000;
const OUTPUT_RATE: u32 = 24_000;
const CHUNK: usize = 1_600; // 100 ms
/// Seuil de présence de voix d'un bloc, identique en entrée et en sortie.
const VOICE_DBFS: f32 = -45.0;
/// Taille maximale des données base64 conservées dans une fixture.
const FIXTURE_DATA_MAX: usize = 4_096;

#[derive(Debug, Parser)]
#[command(about = "Spike S-a : traduction vocale Gemini Live")]
struct Args {
    /// WAV mono 16 kHz à traduire.
    #[arg(long)]
    input: PathBuf,
    /// Langue cible (BCP-47).
    #[arg(long, default_value = "fr")]
    target: String,
    /// echoTargetLanguage = true (répéter la parole déjà dans la langue cible).
    #[arg(long)]
    echo: bool,
    /// Ne pas demander la reprise de session (`sessionResumption`).
    #[arg(long)]
    no_resumption: bool,
    /// N'envoie pas les blocs silencieux (VAD) ; `audioStreamEnd` au début de chaque silence.
    #[arg(long)]
    skip_silence: bool,
    /// Secondes de silence envoyées après l'entrée (laisse finir la traduction).
    #[arg(long, default_value_t = 8)]
    tail_silence: u64,
    /// Rejoue l'entrée en boucle pendant ce nombre de secondes (test du goAway : 660).
    #[arg(long, default_value_t = 0)]
    loop_for_secs: u64,
    /// Nombre de sessions simultanées sur la même entrée.
    #[arg(long, default_value_t = 1)]
    sessions: usize,
    #[arg(long, default_value = model_default())]
    model: String,
    /// Voix toute faite pour toute la traduction (`speechConfig.voiceConfig.
    /// prebuiltVoiceConfig.voiceName`) ; sans elle, la voix de chacun est imitée.
    #[arg(long)]
    voice: Option<String>,
    /// Dossier des WAV produits.
    #[arg(long, default_value = "samples/out")]
    out_dir: PathBuf,
    /// Dossier où enregistrer un exemple de chaque type de message serveur.
    #[arg(long)]
    fixtures: Option<PathBuf>,
}

fn model_default() -> &'static str {
    "gemini-3.5-live-translate-preview"
}

#[derive(Debug, Default)]
struct Report {
    setup_ok: bool,
    /// Tout le son est parti avant la fermeture.
    all_sent: bool,
    close: Option<String>,
    first_audio_after_start: Option<Duration>,
    /// Arrivée du dernier bloc traduit contenant de la voix − envoi du dernier bloc source contenant de la voix.
    end_offset: Option<Duration>,
    translated_secs: f32,
    resumption_handles: usize,
    last_handle: Option<String>,
    go_away: Vec<String>,
    resume_test: Option<String>,
    prompt_tokens: u64,
    response_tokens: u64,
    unknown_keys: BTreeSet<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        // tungstenite écrit au niveau trace la demande d'ouverture, clé comprise.
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("tungstenite=info".parse()?),
        )
        .init();
    session::install_crypto_provider();
    let args = Arc::new(Args::parse());
    let key = std::env::var("GEMINI_API_KEY").context("GEMINI_API_KEY absente")?;
    let input = Arc::new(read_wav_16k(&args.input)?);
    println!(
        "Entrée : {} ({:.1} s) → cible {} | echo {} | sessions {}",
        args.input.display(),
        input.len() as f32 / INPUT_RATE as f32,
        args.target,
        args.echo,
        args.sessions
    );
    std::fs::create_dir_all(&args.out_dir)?;
    if let Some(dir) = &args.fixtures {
        std::fs::create_dir_all(dir)?;
    }
    let seen = Arc::new(Mutex::new(BTreeSet::new()));

    let mut tasks = Vec::new();
    for id in 0..args.sessions {
        let (args, key, input, seen) = (args.clone(), key.clone(), input.clone(), seen.clone());
        tasks.push(tokio::spawn(async move {
            let r = run_session(id, &args, &key, &input, &seen).await;
            (id, r.map_err(|e| session::redact(&format!("{e:#}"), &key)))
        }));
    }
    let mut cut = 0;
    for task in tasks {
        let (id, result) = task.await?;
        cut += usize::from(!result.as_ref().is_ok_and(|report| report.all_sent));
        match result {
            Ok(report) => print_report(id, &report),
            Err(e) => println!("\n=== Session {id} : ÉCHEC — {e}"),
        }
    }
    // Un début de transcription ne doit pas passer pour l'extrait entier.
    if cut > 0 {
        bail!("{cut} session(s) coupée(s) avant la fin du son");
    }
    Ok(())
}

async fn run_session(
    id: usize,
    args: &Args,
    key: &str,
    input: &[f32],
    seen: &Mutex<BTreeSet<String>>,
) -> Result<Report> {
    let mut report = Report::default();
    let params = SetupParams {
        model: args.model.clone(),
        target_language_code: args.target.clone(),
        echo_target_language: args.echo,
        session_resumption: !args.no_resumption,
        resume_handle: None,
        context_window_compression: None,
    };

    let mut setup = protocol::setup_message(&params);
    if let Some(voice) = &args.voice {
        let mut v: serde_json::Value = serde_json::from_str(&setup)?;
        v["setup"]["generationConfig"]["speechConfig"] = serde_json::json!({
            "voiceConfig": {"prebuiltVoiceConfig": {"voiceName": voice}}
        });
        setup = v.to_string();
    }
    let mut ws = session::connect(key).await?;
    ws.send(Message::text(setup)).await?;
    match next_json(&mut ws).await? {
        Incoming::Json(text) => {
            let msg = ServerMessage::parse(&text)?;
            save_fixture(args, seen, &text).await?;
            if msg.setup_complete.is_none() {
                bail!("premier message inattendu : {}", truncate(&text, 300));
            }
            report.setup_ok = true;
            println!("[{id}] setupComplete reçu");
        }
        Incoming::Closed(reason) => {
            report.close = Some(reason);
            return Ok(report);
        }
    }

    let (mut sink, mut stream) = ws.split();
    let start = Instant::now();
    let source_voice_end: Arc<Mutex<Option<Instant>>> = Arc::default();

    // Émission en temps réel : un bloc de 100 ms toutes les 100 ms.
    let sender = {
        let (input, source_voice_end) = (input.to_vec(), source_voice_end.clone());
        let (skip_silence, tail, loop_for) =
            (args.skip_silence, args.tail_silence, args.loop_for_secs);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(100));
            let mut vad = Vad::new(VadConfig::new(INPUT_RATE));
            let mut was_speech = false;
            let deadline = start + Duration::from_secs(loop_for);
            loop {
                for chunk in input.chunks(CHUNK) {
                    ticker.tick().await;
                    let speech = vad.process(chunk);
                    if skip_silence && !speech {
                        if was_speech {
                            sink.send(Message::text(protocol::audio_stream_end_message()))
                                .await?;
                        }
                        was_speech = false;
                        continue;
                    }
                    was_speech = speech;
                    sink.send(Message::text(protocol::audio_message(chunk)))
                        .await?;
                    if rms_dbfs(chunk) > VOICE_DBFS {
                        *source_voice_end.lock().await = Some(Instant::now());
                    }
                }
                if Instant::now() >= deadline {
                    break;
                }
                // Pause de 2 s entre deux boucles.
                for _ in 0..20 {
                    ticker.tick().await;
                    sink.send(Message::text(protocol::audio_message(&[0.0; CHUNK])))
                        .await?;
                }
            }
            if skip_silence {
                sink.send(Message::text(protocol::audio_stream_end_message()))
                    .await?;
                tokio::time::sleep(Duration::from_secs(tail)).await;
            } else {
                for _ in 0..tail * 10 {
                    ticker.tick().await;
                    sink.send(Message::text(protocol::audio_message(&[0.0; CHUNK])))
                        .await?;
                }
            }
            sink.send(Message::Close(None)).await?;
            anyhow::Ok(())
        })
    };

    let mut output = Vec::new();
    while let Some(frame) = stream.next().await {
        let text = match frame? {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
            Message::Close(frame) => {
                report.close =
                    Some(frame.map_or("sans motif".into(), |f| format!("{} {}", f.code, f.reason)));
                break;
            }
            _ => continue,
        };
        save_fixture(args, seen, &text).await?;
        let value: serde_json::Value = serde_json::from_str(&text)?;
        if let Some(obj) = value.as_object() {
            for k in obj.keys() {
                if ![
                    "setupComplete",
                    "serverContent",
                    "goAway",
                    "sessionResumptionUpdate",
                    "usageMetadata",
                ]
                .contains(&k.as_str())
                {
                    report.unknown_keys.insert(k.clone());
                }
            }
        }
        let msg = ServerMessage::parse(&text)?;
        for chunk in msg.audio_chunks() {
            let samples = pcm::decode_pcm16le_base64(&chunk.data)?;
            let now = Instant::now();
            report.first_audio_after_start.get_or_insert(now - start);
            if rms_dbfs(&samples) > VOICE_DBFS
                && let Some(end) = *source_voice_end.lock().await
            {
                report.end_offset = Some(now.saturating_duration_since(end));
            }
            output.extend_from_slice(&samples);
        }
        if let Some(content) = &msg.server_content {
            for (label, t) in [
                ("entendu", &content.input_transcription),
                ("traduit", &content.output_transcription),
            ] {
                if let Some(t) = t.as_ref().filter(|t| !t.text.is_empty()) {
                    println!(
                        "[{id}] {:>5.1} s {label} [{}] {}",
                        start.elapsed().as_secs_f32(),
                        t.language_code.as_deref().unwrap_or("?"),
                        t.text
                    );
                }
            }
            for (on, label) in [
                (content.interrupted, "interrupted"),
                (content.generation_complete, "generationComplete"),
                (content.turn_complete, "turnComplete"),
            ] {
                if on {
                    println!("[{id}] {:>5.1} s {label}", start.elapsed().as_secs_f32());
                }
            }
        }
        if let Some(v) = &msg.voice_activity {
            println!(
                "[{id}] {:>5.1} s voiceActivity {} {}",
                start.elapsed().as_secs_f32(),
                v.kind.as_deref().unwrap_or("?"),
                v.audio_offset.as_deref().unwrap_or("")
            );
        }
        if let Some(u) = &msg.session_resumption_update
            && let Some(h) = u.new_handle.as_ref().filter(|_| u.resumable)
        {
            report.resumption_handles += 1;
            report.last_handle = Some(h.clone());
        }
        if let Some(g) = &msg.go_away {
            let left = g.time_left.clone().unwrap_or_else(|| "?".into());
            println!(
                "[{id}] goAway à {:.0} s, timeLeft {left}",
                start.elapsed().as_secs_f32()
            );
            report.go_away.push(format!(
                "à {:.0} s, timeLeft {left}",
                start.elapsed().as_secs_f32()
            ));
            if report.resume_test.is_none() {
                report.resume_test = Some(test_resume(args, key, report.last_handle.clone()).await);
            }
        }
        if let Some(u) = &msg.usage_metadata {
            // usageMetadata arrive par tranches (observé : 50 jetons ≈ 2 s) : on additionne.
            report.prompt_tokens += u.prompt_token_count.unwrap_or(0);
            report.response_tokens += u.response_token_count.unwrap_or(0);
        }
    }
    // Finie juste avant la fermeture, ou jamais.
    let stop = sender.abort_handle();
    let sent = tokio::time::timeout(Duration::from_secs(1), sender).await;
    stop.abort();
    report.all_sent = matches!(sent, Ok(Ok(Ok(()))));

    report.translated_secs = output.len() as f32 / OUTPUT_RATE as f32;
    let path = args.out_dir.join(format!(
        "{}_{}_{}{}{}.wav",
        args.input.file_stem().unwrap_or_default().to_string_lossy(),
        args.target,
        if args.echo { "echo" } else { "noecho" },
        args.voice
            .as_ref()
            .map(|v| format!("_{}_{v}", args.model))
            .unwrap_or_default(),
        if args.sessions > 1 {
            format!("_s{id}")
        } else {
            String::new()
        }
    ));
    write_wav_24k(&path, &output)?;
    println!("[{id}] traduction écrite dans {}", path.display());
    Ok(report)
}

/// Tente de reprendre la session avec le dernier handle sur une nouvelle connexion.
async fn test_resume(args: &Args, key: &str, handle: Option<String>) -> String {
    let Some(handle) = handle else {
        return "impossible : aucun handle de reprise reçu".into();
    };
    let params = SetupParams {
        model: args.model.clone(),
        target_language_code: args.target.clone(),
        echo_target_language: args.echo,
        session_resumption: true,
        resume_handle: Some(handle),
        context_window_compression: None,
    };
    let attempt = async {
        let mut ws = session::connect(key).await?;
        ws.send(Message::text(protocol::setup_message(&params)))
            .await?;
        let result = match next_json(&mut ws).await? {
            Incoming::Json(t) if ServerMessage::parse(&t)?.setup_complete.is_some() => {
                "OK (setupComplete)".to_owned()
            }
            Incoming::Json(t) => format!("réponse inattendue : {}", truncate(&t, 200)),
            Incoming::Closed(r) => format!("refusée : {r}"),
        };
        let _ = ws.close(None).await;
        anyhow::Ok(result)
    };
    match attempt.await {
        Ok(r) => r,
        Err(e) => format!("erreur : {}", session::redact(&format!("{e:#}"), key)),
    }
}

enum Incoming {
    Json(String),
    Closed(String),
}

async fn next_json(ws: &mut WsStream) -> Result<Incoming> {
    while let Some(frame) = tokio::time::timeout(Duration::from_secs(15), ws.next())
        .await
        .context("pas de réponse du serveur en 15 s")?
    {
        match frame? {
            Message::Text(t) => return Ok(Incoming::Json(t.to_string())),
            Message::Binary(b) => {
                return Ok(Incoming::Json(String::from_utf8_lossy(&b).into_owned()));
            }
            Message::Close(f) => {
                return Ok(Incoming::Closed(f.map_or("sans motif".into(), |f| {
                    format!("{} {}", f.code, f.reason)
                })));
            }
            _ => {}
        }
    }
    Ok(Incoming::Closed("flux terminé".into()))
}

/// Enregistre la première occurrence de chaque forme de message (clés de
/// premier niveau et de `serverContent`), données audio tronquées.
async fn save_fixture(args: &Args, seen: &Mutex<BTreeSet<String>>, text: &str) -> Result<()> {
    let Some(dir) = &args.fixtures else {
        return Ok(());
    };
    let mut value: serde_json::Value = serde_json::from_str(text)?;
    let mut keys: Vec<String> = value
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    if let Some(content) = value.get("serverContent").and_then(|c| c.as_object())
        && !content.is_empty()
    {
        keys.retain(|k| k != "serverContent");
        keys.extend(content.keys().map(|k| format!("serverContent.{k}")));
    }
    keys.sort();
    let signature = keys.join("+");
    if !seen.lock().await.insert(signature.clone()) {
        return Ok(());
    }
    truncate_audio_data(&mut value);
    let name: String = signature
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    std::fs::write(
        dir.join(format!("{name}.json")),
        serde_json::to_string_pretty(&value)?,
    )?;
    Ok(())
}

fn truncate_audio_data(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "data"
                    && let Some(s) = v.as_str()
                    && s.len() > FIXTURE_DATA_MAX
                {
                    // Multiple de 4 caractères (base64 valide) et nombre pair d'octets (PCM16).
                    *v = serde_json::Value::String(s[..FIXTURE_DATA_MAX].to_owned());
                } else {
                    truncate_audio_data(v);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(truncate_audio_data),
        _ => {}
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let end = (0..=max)
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0);
    format!("{}…", &s[..end])
}

fn read_wav_16k(path: &Path) -> Result<Vec<f32>> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("lecture de {}", path.display()))?;
    let spec = reader.spec();
    if spec.sample_rate != INPUT_RATE || spec.channels != 1 {
        bail!(
            "{} : {} Hz, {} canal(aux) ; attendu 16000 Hz mono \
             (pw-record --rate 16000 --channels 1 --format s16 fichier.wav)",
            path.display(),
            spec.sample_rate,
            spec.channels
        );
    }
    let samples = match spec.sample_format {
        hound::SampleFormat::Int if spec.bits_per_sample == 16 => reader
            .samples::<i16>()
            .map(|s| s.map(pcm::i16_to_f32))
            .collect::<Result<Vec<_>, _>>()?,
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<Vec<_>, _>>()?,
        _ => bail!("format non pris en charge : {spec:?}"),
    };
    Ok(samples)
}

fn write_wav_24k(path: &Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: OUTPUT_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        writer.write_sample(pcm::f32_to_i16(s))?;
    }
    writer.finalize()?;
    Ok(())
}

fn print_report(id: usize, r: &Report) {
    let ms = |d: Option<Duration>| d.map_or("—".into(), |d| format!("{} ms", d.as_millis()));
    println!("\n=== Rapport session {id}");
    println!(
        "setup accepté            : {}",
        if r.setup_ok { "oui" } else { "NON" }
    );
    println!(
        "son envoyé en entier     : {}",
        if r.all_sent { "oui" } else { "NON" }
    );
    println!(
        "fermeture                : {}",
        r.close.as_deref().unwrap_or("—")
    );
    println!(
        "1er audio après début    : {}",
        ms(r.first_audio_after_start)
    );
    println!("fin voix trad. − source  : {}", ms(r.end_offset));
    println!("audio traduit            : {:.1} s", r.translated_secs);
    println!("handles de reprise reçus : {}", r.resumption_handles);
    println!(
        "goAway                   : {}",
        if r.go_away.is_empty() {
            "aucun".into()
        } else {
            r.go_away.join(" ; ")
        }
    );
    println!(
        "test de reprise          : {}",
        r.resume_test.as_deref().unwrap_or("non effectué")
    );
    println!(
        "jetons (entrée/sortie)   : {} / {}",
        r.prompt_tokens, r.response_tokens
    );
    if !r.unknown_keys.is_empty() {
        println!("clés inconnues           : {:?}", r.unknown_keys);
    }
}
