//! Sonde J4 : comportement du serveur pendant une rotation de connexion.
//!
//! La connexion A reçoit l'entrée en boucle. À `--switch-at`, la connexion B
//! s'ouvre (reprise avec le dernier handle de A, ou session neuve) et reçoit
//! la même entrée, tandis que A continue d'en recevoir. On observe ensuite si A
//! continue de répondre, si elle est fermée (et avec quel code), et si B
//! fonctionne. Option : `--compression` (setup avec `contextWindowCompression`).
//!
//! Écrit aussi les arrivées des blocs audio (`--arrivals fichier.csv` :
//! instant, connexion, échantillons, niveau) pour étudier la gigue de sortie.
//!
//! Exemple : `mise exec -- cargo run --release -p voxbridge-gemini --example
//! probe_rotation -- --input samples/fr2_pause.wav --mode resume`
//! La clé est lue dans `GEMINI_API_KEY` et n'est jamais affichée.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;
use voxbridge_core::pcm;
use voxbridge_core::vad::rms_dbfs;
use voxbridge_gemini::protocol::{self, Compression, ServerMessage, SetupParams};
use voxbridge_gemini::session::{self, WsStream};

const INPUT_RATE: u32 = 16_000;
const OUTPUT_RATE: f64 = 24_000.0;
const CHUNK: usize = 1_600;
/// Seuil de voix d'un bloc traduit.
const VOICE_DBFS: f32 = -45.0;
/// Largeur des tranches du résumé.
const BUCKET: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    /// B reprend la session de A avec son dernier handle.
    Resume,
    /// B ouvre une session neuve.
    Fresh,
    /// Pas de connexion B (A seule : gigue, compression).
    None,
}

#[derive(Debug, Parser)]
#[command(about = "Sonde J4 : rotation de connexion Gemini")]
struct Args {
    #[arg(long)]
    input: PathBuf,
    #[arg(long, default_value = "en")]
    target: String,
    #[arg(long, value_enum, default_value_t = Mode::Resume)]
    mode: Mode,
    /// Ouverture de B (secondes après le début de l'envoi à A).
    #[arg(long, default_value_t = 40)]
    switch_at: u64,
    /// Durée d'observation après l'ouverture de B.
    #[arg(long, default_value_t = 40)]
    observe: u64,
    /// Setup avec `contextWindowCompression: { slidingWindow: {} }`.
    #[arg(long)]
    compression: bool,
    #[arg(long, default_value = "gemini-3.5-live-translate-preview")]
    model: String,
    /// CSV des arrivées de blocs audio.
    #[arg(long)]
    arrivals: Option<PathBuf>,
}

#[derive(Default)]
struct ConnStats {
    setup_at: Option<Duration>,
    close: Option<(Duration, String)>,
    go_away: Option<Duration>,
    handles: usize,
    last_handle: Option<String>,
    /// Par tranche : (messages serverContent, secondes d'audio, secondes de voix).
    buckets: Vec<(u32, f64, f64)>,
    texts: Vec<(Duration, String)>,
}

impl ConnStats {
    fn bucket(&mut self, at: Duration) -> &mut (u32, f64, f64) {
        let i = (at.as_secs_f64() / BUCKET.as_secs_f64()) as usize;
        if self.buckets.len() <= i {
            self.buckets.resize(i + 1, (0, 0.0, 0.0));
        }
        &mut self.buckets[i]
    }
}

struct Conn {
    name: &'static str,
    sink: SplitSink<WsStream, Message>,
    stream: SplitStream<WsStream>,
    stats: ConnStats,
    open: bool,
}

async fn open(name: &'static str, key: &str, params: &SetupParams, t0: Instant) -> Result<Conn> {
    let ws = session::connect(key).await?;
    let (mut sink, stream) = ws.split();
    sink.send(Message::text(protocol::setup_message(params)))
        .await?;
    println!(
        "[{:6.1} s] {name} : setup envoyé",
        t0.elapsed().as_secs_f64()
    );
    Ok(Conn {
        name,
        sink,
        stream,
        stats: ConnStats::default(),
        open: true,
    })
}

/// Prochaine trame d'une connexion ouverte ; en attente infinie sinon.
async fn next_frame(
    conn: &mut Option<Conn>,
) -> Option<Result<Message, tokio_tungstenite::tungstenite::Error>> {
    match conn {
        Some(c) if c.open => c.stream.next().await,
        _ => std::future::pending().await,
    }
}

fn on_frame(
    conn: &mut Conn,
    frame: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    t0: Instant,
    arrivals: &mut Option<std::fs::File>,
) {
    let at = t0.elapsed();
    let text = match frame {
        Some(Ok(Message::Text(t))) => t.to_string(),
        Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
        Some(Ok(Message::Close(f))) => {
            let reason = f.map_or("sans code".into(), |f| format!("{} {}", f.code, f.reason));
            println!(
                "[{:6.1} s] {} : FERMÉE ({reason})",
                at.as_secs_f64(),
                conn.name
            );
            conn.stats.close = Some((at, reason));
            conn.open = false;
            return;
        }
        Some(Ok(_)) => return,
        Some(Err(e)) => {
            println!("[{:6.1} s] {} : erreur {e}", at.as_secs_f64(), conn.name);
            conn.stats.close = Some((at, format!("erreur {e}")));
            conn.open = false;
            return;
        }
        None => {
            println!("[{:6.1} s] {} : flux terminé", at.as_secs_f64(), conn.name);
            conn.stats.close = Some((at, "flux terminé".into()));
            conn.open = false;
            return;
        }
    };
    let Ok(msg) = ServerMessage::parse(&text) else {
        println!(
            "[{:6.1} s] {} : message illisible",
            at.as_secs_f64(),
            conn.name
        );
        return;
    };
    if msg.setup_complete.is_some() {
        println!("[{:6.1} s] {} : setupComplete", at.as_secs_f64(), conn.name);
        conn.stats.setup_at = Some(at);
    }
    if let Some(g) = &msg.go_away {
        println!(
            "[{:6.1} s] {} : goAway (timeLeft {:?})",
            at.as_secs_f64(),
            conn.name,
            g.time_left
        );
        conn.stats.go_away = Some(at);
    }
    if let Some(u) = &msg.session_resumption_update
        && u.resumable
        && u.new_handle.is_some()
    {
        conn.stats.handles += 1;
        conn.stats.last_handle = u.new_handle.clone();
    }
    if let Some(content) = &msg.server_content {
        let mut audio = 0.0;
        let mut voice = 0.0;
        for chunk in msg.audio_chunks() {
            if let Ok(samples) = pcm::decode_pcm16le_base64(&chunk.data) {
                let secs = samples.len() as f64 / OUTPUT_RATE;
                let level = rms_dbfs(&samples);
                audio += secs;
                if level > VOICE_DBFS {
                    voice += secs;
                }
                if let Some(f) = arrivals {
                    let _ = writeln!(
                        f,
                        "{},{},{},{:.1}",
                        at.as_micros(),
                        conn.name,
                        samples.len(),
                        level
                    );
                }
            }
        }
        let b = conn.stats.bucket(at);
        b.0 += 1;
        b.1 += audio;
        b.2 += voice;
        if let Some(t) = &content.output_transcription
            && !t.text.is_empty()
        {
            conn.stats.texts.push((at, t.text.clone()));
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    session::install_crypto_provider();
    let args = Args::parse();
    let key =
        std::env::var("GEMINI_API_KEY").context("GEMINI_API_KEY absente (mise.local.toml)")?;
    let input = read_wav_16k(&args.input)?;
    let mut arrivals = match &args.arrivals {
        Some(path) => {
            let mut f = std::fs::File::create(path)?;
            writeln!(f, "t_us,conn,samples,dbfs")?;
            Some(f)
        }
        None => None,
    };
    let params = |resume_handle: Option<String>| SetupParams {
        model: args.model.clone(),
        target_language_code: args.target.clone(),
        echo_target_language: true,
        session_resumption: true,
        resume_handle,
        context_window_compression: args.compression.then(Compression::default),
    };
    println!(
        "Entrée {} en boucle → {} | mode {:?} | compression {} | B à {} s, observation {} s",
        args.input.display(),
        args.target,
        args.mode,
        args.compression,
        args.switch_at,
        args.observe
    );

    let t0 = Instant::now();
    let mut a = Some(open("A", &key, &params(None), t0).await?);
    // Attente du setupComplete de A (ou de son refus).
    while a
        .as_ref()
        .is_some_and(|c| c.open && c.stats.setup_at.is_none())
    {
        let frame = tokio::time::timeout(Duration::from_secs(15), next_frame(&mut a))
            .await
            .context("pas de réponse au setup en 15 s")?;
        on_frame(a.as_mut().expect("ouverte"), frame, t0, &mut arrivals);
    }
    if a.as_ref().is_some_and(|c| !c.open) {
        bail!("setup refusé (voir la fermeture ci-dessus)");
    }

    let sending_start = Instant::now();
    let switch_at = Duration::from_secs(args.switch_at);
    let end = switch_at + Duration::from_secs(args.observe);
    let mut b: Option<Conn> = None;
    let mut pos = 0usize;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let elapsed = sending_start.elapsed();
                if elapsed >= end {
                    break;
                }
                if b.is_none() && args.mode != Mode::None && elapsed >= switch_at {
                    let handle = match args.mode {
                        Mode::Resume => a.as_ref().and_then(|c| c.stats.last_handle.clone()),
                        _ => None,
                    };
                    if args.mode == Mode::Resume && handle.is_none() {
                        println!("aucun handle reçu de A : reprise impossible");
                    }
                    b = Some(open("B", &key, &params(handle), t0).await?);
                }
                let block: Vec<f32> = (0..CHUNK).map(|i| input[(pos + i) % input.len()]).collect();
                pos = (pos + CHUNK) % input.len();
                let msg = protocol::audio_message(&block);
                for c in [a.as_mut(), b.as_mut()].into_iter().flatten() {
                    if c.open && c.sink.send(Message::text(msg.clone())).await.is_err() {
                        println!("[{:6.1} s] {} : envoi impossible", t0.elapsed().as_secs_f64(), c.name);
                        c.open = false;
                    }
                }
            }
            frame = next_frame(&mut a) => on_frame(a.as_mut().expect("ouverte"), frame, t0, &mut arrivals),
            frame = next_frame(&mut b) => on_frame(b.as_mut().expect("ouverte"), frame, t0, &mut arrivals),
        }
    }
    for c in [a.as_mut(), b.as_mut()].into_iter().flatten() {
        if c.open {
            let _ = c.sink.send(Message::Close(None)).await;
        }
    }

    println!("\nTranches de 5 s depuis l'ouverture de A : messages / audio reçu (s) / voix (s)");
    let n = [&a, &b]
        .iter()
        .filter_map(|c| c.as_ref())
        .map(|c| c.stats.buckets.len())
        .max()
        .unwrap_or(0);
    for i in 0..n {
        let cell = |c: &Option<Conn>| {
            c.as_ref()
                .and_then(|c| c.stats.buckets.get(i))
                .map_or("—".to_owned(), |(m, s, v)| {
                    format!("{m:3} / {s:4.1} / {v:4.1}")
                })
        };
        println!(
            "{:4}-{:<4} s  A {:<22} B {}",
            i * 5,
            i * 5 + 5,
            cell(&a),
            cell(&b)
        );
    }
    for c in [&a, &b].into_iter().flatten() {
        let s = &c.stats;
        println!(
            "\n{} : setup {:?}, goAway {:?}, handles {}, fermeture {:?}",
            c.name, s.setup_at, s.go_away, s.handles, s.close
        );
        let last: Vec<String> = s
            .texts
            .iter()
            .rev()
            .take(12)
            .rev()
            .map(|(t, x)| format!("[{:.0}]{x}", t.as_secs_f64()))
            .collect();
        println!("  derniers textes traduits : {}", last.join(""));
    }
    Ok(())
}

fn read_wav_16k(path: &Path) -> Result<Vec<f32>> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("lecture de {}", path.display()))?;
    let spec = reader.spec();
    if spec.sample_rate != INPUT_RATE || spec.channels != 1 {
        bail!("{} : 16 kHz mono attendu ({spec:?})", path.display());
    }
    match spec.sample_format {
        hound::SampleFormat::Int if spec.bits_per_sample == 16 => Ok(reader
            .samples::<i16>()
            .map(|s| s.map(pcm::i16_to_f32))
            .collect::<Result<Vec<_>, _>>()?),
        hound::SampleFormat::Float => Ok(reader.samples::<f32>().collect::<Result<Vec<_>, _>>()?),
        _ => bail!("format non pris en charge : {spec:?}"),
    }
}
