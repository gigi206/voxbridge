//! Essai S-i : assistant d'aide en direct (questions, vérification des faits,
//! termes techniques) sur un dialogue de test (`spike_dialogue`).
//!
//! - `text` : modèles texte (`generateContent`) appelés à la fin de chaque
//!   réplique de l'interlocuteur, mêmes requêtes pour tous les modèles ; arrivée
//!   estimée = fin de la réplique + délai de la transcription + durée de l'appel.
//! - `live` : un modèle Live écoute le dialogue en temps réel (une seule voie
//!   audio, les deux voix mélangées) ; sa réponse parlée est lue par sa
//!   transcription.
//! - `score` : notation selon la grille fixée avant les essais (`attendu.json`).
//!
//! La clé est lue dans `GEMINI_API_KEY` et n'est jamais affichée.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use voxbridge_gemini::protocol;
use voxbridge_gemini::session::redact;

const REST: &str = "https://generativelanguage.googleapis.com/v1beta/models/";
const WS: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.VERSION.GenerativeService.BidiGenerateContent";
const RATE: usize = 16_000;
const CHUNK: usize = RATE / 10;

const SYSTEM: &str = "Tu assistes discrètement « Moi » pendant une conversation orale en direct avec \
« Interlocuteur ». Tu reçois la transcription automatique de la conversation : elle peut contenir des \
erreurs de reconnaissance (mots mal entendus, chiffres écrits en lettres). Analyse seulement les \
nouvelles répliques indiquées, le reste sert de contexte. Produis une fiche seulement dans ces cas :\n\
- question : l'Interlocuteur pose une question de connaissance ou de calcul à laquelle Moi pourrait \
devoir répondre ; donne une réponse courte et exacte que Moi peut dire ;\n\
- verification : une affirmation factuelle, de l'un ou de l'autre, est fausse ou douteuse ; donne la \
correction avec le bon chiffre ou le bon fait ;\n\
- terme : un terme technique ou un sigle peu courant que Moi pourrait ne pas connaître ; définition en \
une phrase.\n\
Pas de fiche pour les politesses, les opinions, l'organisation, les questions personnelles, ni pour une \
affirmation exacte. Si rien ne mérite une fiche, renvoie une liste vide. Chaque fiche tient en deux \
phrases au plus, en français.";

const FORMAT: &str = "Réponds uniquement par un objet JSON de la forme \
{\"fiches\": [{\"type\": \"question|verification|terme\", \"replique\": <numéro>, \"texte\": \"…\"}]}.";

const LIVE_SYSTEM: &str = "Tu écoutes en silence une conversation orale entre deux personnes : \
l'utilisateur, qui t'utilise comme assistant discret, et son interlocuteur. Ne réponds pas à leurs \
questions personnelles et ne participe pas à la conversation. Parle seulement dans trois cas : une \
question de connaissance ou de calcul est posée (donne la réponse) ; une affirmation factuelle est fausse \
(donne la correction) ; un terme technique peu courant est employé (définis-le). Alors parle en une phrase \
courte, en français. Dans tous les autres cas, reste totalement silencieux.";

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Text(TextArgs),
    Live(LiveArgs),
    Score(ScoreArgs),
    Ask(AskArgs),
}

#[derive(clap::Args)]
struct TextArgs {
    /// Dialogue `qui|texte` (locuteurs, et texte exact avec `--script`).
    #[arg(long)]
    dialogue: PathBuf,
    /// Rapport de `voxbridge transcribe --mode dictee` (sinon le texte exact).
    #[arg(long)]
    stt: Option<PathBuf>,
    /// Modèle : `id[@réflexion][/pause entre deux appels en s]`.
    #[arg(long = "model", required = true)]
    models: Vec<String>,
    /// Contexte donné par l'utilisateur.
    #[arg(long)]
    context: Option<String>,
    #[arg(long, default_value_t = 30)]
    timeout: u64,
    /// Déclencher après chaque réplique (les deux côtés), pas seulement
    /// après celles de l'interlocuteur.
    #[arg(long)]
    every_line: bool,
    /// Journal JSONL des appels.
    #[arg(long)]
    out: PathBuf,
}

#[derive(clap::Args)]
struct LiveArgs {
    /// Dialogue mélangé (16 kHz mono).
    #[arg(long)]
    audio: PathBuf,
    #[arg(long)]
    model: String,
    /// Niveau de réflexion (Extended Thinking).
    #[arg(long)]
    thinking: Option<String>,
    /// Version de l'API (v1beta, v1alpha).
    #[arg(long, default_value = "v1beta")]
    api: String,
    /// Demande « proactiveAudio » (se taire si ce n'est pas utile).
    #[arg(long)]
    proactive: bool,
    /// Attente après la fin du dialogue (s).
    #[arg(long, default_value_t = 60)]
    tail: u64,
    /// Silence qui termine un tour de parole (ms), détection automatique.
    #[arg(long)]
    silence_ms: Option<u32>,
    /// Fin de parole détectée plus vite (END_SENSITIVITY_HIGH).
    #[arg(long)]
    eos_high: bool,
    /// Le modèle n'est pas coupé quand la parole reprend.
    #[arg(long)]
    no_interruption: bool,
    /// Tours signalés par voxbridge (activityStart/End aux bornes de chaque
    /// réplique de cette chronologie) au lieu de la détection du serveur.
    #[arg(long)]
    manual: Option<PathBuf>,
    /// Manuel : délai entre la fin de la parole et activityEnd (s), comme un
    /// détecteur de silence local.
    #[arg(long, default_value_t = 0.3)]
    hangover: f64,
    /// Setup seul (vérifier qu'il est accepté), sans audio.
    #[arg(long)]
    setup_only: bool,
    /// Journal JSONL des événements et des tours de parole.
    #[arg(long)]
    out: PathBuf,
}

#[derive(clap::Args)]
struct ScoreArgs {
    #[arg(long)]
    expected: PathBuf,
    #[arg(long)]
    timeline: PathBuf,
    /// Délai de la transcription ajouté aux appels texte (s).
    #[arg(long, default_value_t = 1.5)]
    stt_delay: f64,
    #[arg(required = true)]
    logs: Vec<PathBuf>,
}

fn key() -> Result<String> {
    std::env::var("GEMINI_API_KEY").context("GEMINI_API_KEY absente")
}

// ---------- dialogue et transcription ----------

fn speakers(dialogue: &Path) -> Result<Vec<(String, String)>> {
    std::fs::read_to_string(dialogue)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (who, said) = l.split_once('|').context("ligne sans « | »")?;
            Ok((who.to_owned(), said.trim().to_owned()))
        })
        .collect()
}

/// Rapport de dictée : en-tête `NN.wav : …` (ou `NN_16k.wav`) puis texte
/// indenté ; chaque réplique y est, même reconnue vide.
fn stt_report(path: &Path, n: usize) -> Result<Vec<String>> {
    let mut texts = vec![None; n];
    let mut current = None;
    for line in std::fs::read_to_string(path)?.lines() {
        if let Some(text) = line.strip_prefix("   ") {
            if let Some(i) = current.take() {
                texts[i] = Some(text.trim().to_owned());
            }
        } else if let Some((name, _)) = line.split_once(" : ") {
            current = name
                .split(['_', '.'])
                .next()
                .and_then(|d| d.parse::<usize>().ok())
                .filter(|&k| (1..=n).contains(&k))
                .map(|k| k - 1);
            if let Some(i) = current {
                texts[i].get_or_insert_default();
            }
        }
    }
    let missing = |(i, text): (usize, Option<String>)| {
        text.with_context(|| format!("réplique {} absente du rapport", i + 1))
    };
    texts.into_iter().enumerate().map(missing).collect()
}

fn transcript(lines: &[(String, String)], texts: &[String], upto: usize, from: usize) -> String {
    let mut s = String::from("Transcription (répliques numérotées) :\n");
    for (i, ((who, _), text)) in lines.iter().zip(texts).enumerate().take(upto) {
        let who = if who == "moi" { "Moi" } else { "Interlocuteur" };
        let text = if text.is_empty() { "(inaudible)" } else { text };
        s.push_str(&format!("[{}] {who} : {text}\n", i + 1));
    }
    s.push_str(&format!(
        "\nNouvelles répliques à analyser : de {from} à {upto}."
    ));
    s
}

// ---------- modèles texte ----------

#[derive(Debug, Clone, Copy)]
struct Variant {
    inline_system: bool,
    schema: bool,
    thinking: bool,
}

struct ModelSpec {
    /// Tel que demandé, sans la pause : deux réflexions du même modèle se
    /// notent à part.
    name: String,
    id: String,
    level: Option<String>,
    pause: f64,
}

fn parse_spec(s: &str) -> Result<ModelSpec> {
    if s.contains('+') {
        let (rest, pause) = match s.rsplit_once('/') {
            Some((r, p)) if !p.contains('@') && !p.contains('+') => {
                (r, p.parse().context("pause")?)
            }
            _ => (s, 4.0),
        };
        return Ok(ModelSpec {
            name: rest.to_owned(),
            id: rest.to_owned(),
            level: None,
            pause,
        });
    }
    let (rest, pause) = match s.split_once('/') {
        Some((r, p)) => (r, p.parse().context("pause")?),
        None => (s, 4.0),
    };
    let (id, level) = match rest.split_once('@') {
        Some((i, l)) => (i.to_owned(), Some(l.to_owned())),
        None => (rest.to_owned(), None),
    };
    Ok(ModelSpec {
        name: rest.to_owned(),
        id,
        level,
        pause,
    })
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {"fiches": {"type": "array", "items": {
            "type": "object",
            "properties": {
                "type": {"type": "string", "enum": ["question", "verification", "terme"]},
                "replique": {"type": "integer"},
                "texte": {"type": "string"}
            },
            "required": ["type", "replique", "texte"]
        }}},
        "required": ["fiches"]
    })
}

fn body(spec: &ModelSpec, v: Variant, prompt: &str, context: Option<&str>) -> Value {
    let mut user = String::new();
    if v.inline_system {
        user.push_str(SYSTEM);
        user.push_str("\n\n");
    }
    if !v.schema {
        user.push_str(FORMAT);
        user.push_str("\n\n");
    }
    if let Some(c) = context {
        user.push_str(&format!("Contexte donné par Moi : {c}\n\n"));
    }
    user.push_str(prompt);
    let mut generation = json!({"responseMimeType": "application/json"});
    if v.schema {
        generation["responseJsonSchema"] = schema();
    }
    if let (true, Some(level)) = (v.thinking, &spec.level) {
        generation["thinkingConfig"] = json!({"thinkingLevel": level});
    }
    let mut b = json!({
        "contents": [{"role": "user", "parts": [{"text": user}]}],
        "generationConfig": generation,
    });
    if !v.inline_system {
        b["systemInstruction"] = json!({"parts": [{"text": SYSTEM}]});
    }
    b
}

struct Reply {
    status: u16,
    seconds: f64,
    body: Value,
}

fn call(key: &str, model: &str, body: &Value, timeout: Duration) -> Result<Reply> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into();
    let t = Instant::now();
    let response = agent
        .post(format!("{REST}{model}:generateContent"))
        .header("x-goog-api-key", key)
        .header("content-type", "application/json")
        .send(body.to_string())
        .map_err(|e| anyhow::anyhow!(redact(&e.to_string(), key)))?;
    let status = response.status().as_u16();
    let text = response.into_body().read_to_string().unwrap_or_default();
    let seconds = t.elapsed().as_secs_f64();
    let body = serde_json::from_str(&redact(&text, key)).unwrap_or(Value::String(text));
    Ok(Reply {
        status,
        seconds,
        body,
    })
}

/// Texte de la réponse (sans les pensées) et fiches lues dedans.
fn cards(body: &Value) -> (String, Option<Vec<Value>>) {
    let text: String = body
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p.get("thought") != Some(&json!(true)))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let parsed = text
        .find('{')
        .zip(text.rfind('}'))
        // `}` avant `{` : découpe vide, pas de panique.
        .and_then(|(a, b)| serde_json::from_str::<Value>(text.get(a..=b)?).ok())
        .and_then(|v| v.get("fiches").and_then(Value::as_array).cloned());
    (text, parsed)
}

/// Premier essai : quels réglages le modèle accepte (une requête par refus).
fn probe(key: &str, spec: &ModelSpec, timeout: Duration) -> Result<(Variant, Vec<String>)> {
    let mut v = Variant {
        inline_system: false,
        schema: true,
        thinking: spec.level.is_some(),
    };
    let lines = vec![("autre".to_owned(), String::new())];
    let prompt = transcript(&lines, &["Bonjour, ça va ?".to_owned()], 1, 1);
    let mut notes = Vec::new();
    for _ in 0..4 {
        let r = call(key, &spec.id, &body(spec, v, &prompt, None), timeout)?;
        if r.status == 200 {
            return Ok((v, notes));
        }
        let msg = r
            .body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("");
        let short: String = msg.chars().take(160).collect();
        notes.push(format!("HTTP {} : {short}", r.status));
        let lower = msg.to_lowercase();
        if r.status != 400 {
            bail!("{}: {}", spec.name, notes.join(" | "));
        } else if v.thinking && lower.contains("thinking") {
            v.thinking = false;
        } else if v.schema && (lower.contains("schema") || lower.contains("json")) {
            v.schema = false;
        } else if !v.inline_system && (lower.contains("instruction") || lower.contains("system")) {
            v.inline_system = true;
        } else {
            bail!("{}: {}", spec.name, notes.join(" | "));
        }
    }
    bail!("{}: {}", spec.name, notes.join(" | "))
}

fn run_text(args: TextArgs) -> Result<()> {
    let key = key()?;
    let lines = speakers(&args.dialogue)?;
    let texts = match &args.stt {
        Some(p) => stt_report(p, lines.len())?,
        None => lines.iter().map(|(_, t)| t.clone()).collect(),
    };
    let source = args
        .stt
        .as_ref()
        .and_then(|p| p.file_stem())
        .map_or("texte exact".to_owned(), |s| {
            s.to_string_lossy().into_owned()
        });
    // Déclencheurs : fin de chaque réplique de l'interlocuteur.
    let mut triggers = Vec::new();
    let mut from = 1;
    for (i, (who, _)) in lines.iter().enumerate() {
        if who == "autre" || args.every_line {
            triggers.push((from, i + 1));
            from = i + 2;
        }
    }
    let out = Arc::new(Mutex::new(std::fs::File::create(&args.out)?));
    let timeout = Duration::from_secs(args.timeout);
    let specs: Vec<ModelSpec> = args
        .models
        .iter()
        .map(|s| parse_spec(s))
        .collect::<Result<_>>()?;
    std::thread::scope(|scope| {
        for spec in &specs {
            let (key, lines, texts, out, source) = (&key, &lines, &texts, out.clone(), &source);
            let (triggers, context) = (&triggers, args.context.as_deref());
            scope.spawn(move || {
                let write = |v: Value| {
                    let mut f = out.lock().expect("verrou");
                    let _ = writeln!(f, "{v}");
                };
                let variant = match probe(key, spec, timeout) {
                    Ok((v, notes)) => {
                        println!("{} : réglages acceptés {v:?} {notes:?}", spec.name);
                        write(json!({"kind": "sonde", "model": spec.name, "variant": format!("{v:?}"), "refus": notes}));
                        v
                    }
                    Err(e) => {
                        println!("{} : abandon ({e})", spec.name);
                        write(json!({"kind": "sonde", "model": spec.name, "erreur": e.to_string()}));
                        return;
                    }
                };
                let mut last = Instant::now();
                for &(from, upto) in triggers {
                    let wait = Duration::from_secs_f64(spec.pause).saturating_sub(last.elapsed());
                    std::thread::sleep(wait);
                    last = Instant::now();
                    let prompt = transcript(lines, texts, upto, from);
                    let b = body(spec, variant, &prompt, context);
                    let rec = match call(key, &spec.id, &b, timeout) {
                        Ok(r) => {
                            let (text, fiches) = cards(&r.body);
                            let usage = r.body.get("usageMetadata").cloned().unwrap_or(Value::Null);
                            let err = r.body.pointer("/error/message").cloned();
                            println!(
                                "{:24} [{from:2}-{upto:2}] HTTP {} {:5.2} s {} fiche(s)",
                                spec.name,
                                r.status,
                                r.seconds,
                                fiches.as_ref().map_or("?".into(), |f| f.len().to_string())
                            );
                            json!({"kind": "appel", "model": spec.name, "source": source,
                                   "from": from, "upto": upto, "status": r.status,
                                   "latence": r.seconds, "fiches": fiches,
                                   "brut": if fiches.is_none() { Value::String(text) } else { Value::Null },
                                   "erreur": err, "usage": usage})
                        }
                        Err(e) => {
                            println!("{:24} [{from:2}-{upto:2}] échec : {e}", spec.name);
                            json!({"kind": "appel", "model": spec.name, "source": source,
                                   "from": from, "upto": upto, "status": 0, "erreur": e.to_string()})
                        }
                    };
                    write(rec);
                }
            });
        }
    });
    Ok(())
}

// ---------- modèle Live ----------

fn read_wav(path: &Path) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path)?;
    let spec = r.spec();
    if spec.sample_rate as usize != RATE || spec.channels != 1 {
        bail!("WAV attendu : 16 kHz mono");
    }
    Ok(r.samples::<i16>()
        .map(|s| s.map(|v| f32::from(v) / 32768.0))
        .collect::<Result<_, _>>()?)
}

#[tokio::main(flavor = "current_thread")]
async fn run_live(args: LiveArgs) -> Result<()> {
    voxbridge_gemini::session::install_crypto_provider();
    let key = key()?;
    let audio = if args.setup_only {
        Vec::new()
    } else {
        read_wav(&args.audio)?
    };
    let mut generation = json!({"responseModalities": ["AUDIO"]});
    if let Some(level) = &args.thinking {
        generation["thinkingConfig"] = json!({"thinkingLevel": level});
    }
    let mut setup = json!({
        "model": format!("models/{}", args.model),
        "generationConfig": generation,
        "systemInstruction": {"parts": [{"text": LIVE_SYSTEM}]},
        "inputAudioTranscription": {},
        "outputAudioTranscription": {},
    });
    let mut detection = json!({});
    if let Some(ms) = args.silence_ms {
        detection["silenceDurationMs"] = json!(ms);
    }
    if args.eos_high {
        detection["endOfSpeechSensitivity"] = json!("END_SENSITIVITY_HIGH");
    }
    let mut input = json!({});
    if args.manual.is_some() {
        detection = json!({"disabled": true});
    }
    if detection.as_object().is_some_and(|o| !o.is_empty()) {
        input["automaticActivityDetection"] = detection;
    }
    if args.no_interruption {
        input["activityHandling"] = json!("NO_INTERRUPTION");
    }
    if input.as_object().is_some_and(|o| !o.is_empty()) {
        setup["realtimeInputConfig"] = input;
    }
    if args.proactive {
        setup["proactivity"] = json!({"proactiveAudio": true});
    }
    let mut request = WS.replace("VERSION", &args.api).into_client_request()?;
    request
        .headers_mut()
        .insert("x-goog-api-key", HeaderValue::from_str(&key)?);
    let (ws, _) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(|e| anyhow::anyhow!(redact(&e.to_string(), &key)))?;
    let (mut tx, mut rx) = ws.split();
    tx.send(Message::text(json!({"setup": setup}).to_string()))
        .await?;
    let mut out = std::fs::File::create(&args.out)?;
    let mut log = |v: Value| {
        let _ = writeln!(out, "{v}");
    };
    // Attente du setupComplete.
    loop {
        match rx.next().await {
            Some(Ok(Message::Text(t))) => {
                let v: Value = serde_json::from_str(&t)?;
                if v.get("setupComplete").is_some() {
                    println!("setup accepté ({} via {})", args.model, args.api);
                    break;
                }
            }
            Some(Ok(Message::Binary(b))) => {
                let v: Value = serde_json::from_slice(&b)?;
                if v.get("setupComplete").is_some() {
                    println!("setup accepté ({} via {})", args.model, args.api);
                    break;
                }
            }
            Some(Ok(Message::Close(f))) => {
                let why = f.map(|f| f.reason.to_string()).unwrap_or_default();
                println!("setup refusé : {why}");
                log(json!({"kind": "refus", "model": args.model, "raison": why}));
                return Ok(());
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => bail!(redact(&e.to_string(), &key)),
            None => bail!("connexion fermée"),
        }
    }
    if args.setup_only {
        return Ok(());
    }
    let t0 = Instant::now();
    let duration = audio.len() as f64 / RATE as f64;
    let tail = args.tail;
    // Bornes des tours (manuel) : (instant, début ?).
    let mut marks: Vec<(f64, bool)> = Vec::new();
    if let Some(path) = &args.manual {
        for row in std::fs::read_to_string(path)?.lines().skip(1) {
            let f: Vec<&str> = row.split('\t').collect();
            if let [_, _, start, end] = f[..] {
                marks.push((start.parse()?, true));
                marks.push((end.parse::<f64>()? + args.hangover, false));
            }
        }
        marks.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    let sender = tokio::spawn(async move {
        let mut marks = marks.into_iter().peekable();
        for (k, chunk) in audio.chunks(CHUNK).enumerate() {
            let at = t0 + Duration::from_millis(100 * k as u64);
            tokio::time::sleep_until(at.into()).await;
            while let Some(&(when, start)) = marks.peek() {
                if when > k as f64 / 10.0 {
                    break;
                }
                marks.next();
                let m = if start {
                    json!({"realtimeInput": {"activityStart": {}}})
                } else {
                    json!({"realtimeInput": {"activityEnd": {}}})
                };
                if tx.send(Message::text(m.to_string())).await.is_err() {
                    return tx;
                }
            }
            if let Err(e) = tx.send(Message::text(protocol::audio_message(chunk))).await {
                eprintln!("envoi de l'audio interrompu : {e}");
                return tx;
            }
        }
        // Comme une vraie capture : du silence continue d'arriver.
        let silence = vec![0.0f32; CHUNK];
        let n = audio.len().div_ceil(CHUNK);
        for k in n..n + 10 * tail as usize {
            let at = t0 + Duration::from_millis(100 * k as u64);
            tokio::time::sleep_until(at.into()).await;
            if tx
                .send(Message::text(protocol::audio_message(&silence)))
                .await
                .is_err()
            {
                return tx;
            }
        }
        tx
    });
    let end = t0 + Duration::from_secs_f64(duration) + Duration::from_secs(args.tail);
    let mut turn_text = String::new();
    let mut turn_start: Option<f64> = None;
    let mut heard = String::new();
    let mut turns = Vec::new();
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let Ok(next) = tokio::time::timeout(left, rx.next()).await else {
            break;
        };
        let t = t0.elapsed().as_secs_f64();
        let text = match next {
            Some(Ok(Message::Text(s))) => s.to_string(),
            Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
            Some(Ok(Message::Close(f))) => {
                let why = f.map(|f| f.reason.to_string()).unwrap_or_default();
                println!("[{t:6.2}] fermeture : {why}");
                log(json!({"kind": "fermeture", "t": t, "raison": why}));
                break;
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => {
                println!("[{t:6.2}] erreur : {}", redact(&e.to_string(), &key));
                break;
            }
            None => break,
        };
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let sc = v.get("serverContent");
        let mut event = json!({"kind": "evt", "t": t});
        if let Some(s) = sc
            .and_then(|s| s.pointer("/inputTranscription/text"))
            .and_then(Value::as_str)
        {
            heard.push_str(s);
            event["entendu"] = json!(s);
        }
        let audio_parts = sc
            .and_then(|s| s.pointer("/modelTurn/parts"))
            .and_then(Value::as_array)
            .map_or(0, |p| {
                p.iter().filter(|p| p.get("inlineData").is_some()).count()
            });
        let said = sc
            .and_then(|s| s.pointer("/outputTranscription/text"))
            .and_then(Value::as_str);
        if audio_parts > 0 || said.is_some() {
            turn_start.get_or_insert(t);
        }
        if let Some(s) = said {
            turn_text.push_str(s);
            event["dit"] = json!(s);
        }
        for flag in ["turnComplete", "interrupted", "generationComplete"] {
            if sc.and_then(|s| s.get(flag)) == Some(&json!(true)) {
                event[flag] = json!(true);
            }
        }
        if let Some(st) = sc.and_then(|s| s.get("interactionStatus")) {
            event["interactionStatus"] = st.clone();
        }
        if let Some(u) = v.get("usageMetadata") {
            event["usage"] = u.clone();
        }
        if v.get("goAway").is_some() {
            event["goAway"] = v["goAway"].clone();
        }
        let interrupted = event.get("interrupted").is_some();
        let complete = event.get("turnComplete").is_some();
        if event.as_object().is_some_and(|o| o.len() > 2) {
            log(event);
        } else if audio_parts == 0 {
            // Message d'un autre type : ses clés, pour le diagnostic.
            let keys: Vec<String> =
                v.as_object()
                    .map_or(vec![text.chars().take(200).collect()], |o| {
                        o.iter()
                            .flat_map(|(k, x)| {
                                let sub: Vec<String> = x
                                    .as_object()
                                    .map_or(vec![], |m| m.keys().cloned().collect());
                                std::iter::once(format!("{k}:{}", sub.join(",")))
                            })
                            .collect()
                    });
            log(json!({"kind": "autre", "t": t, "cles": keys}));
        }
        if (interrupted || complete) && (turn_start.is_some() || !turn_text.is_empty()) {
            let start = turn_start.take().unwrap_or(t);
            let text = std::mem::take(&mut turn_text);
            println!(
                "[{start:6.2}–{t:6.2}] {}« {} »",
                if interrupted { "(coupé) " } else { "" },
                text.trim()
            );
            let tour = json!({"kind": "tour", "model": args.model, "t_debut": start, "t_fin": t,
                              "interrompu": interrupted, "texte": text.trim()});
            log(tour.clone());
            turns.push(tour);
        }
    }
    let _ = sender.await;
    println!("tours de parole : {}", turns.len());
    println!("entendu : {}", heard.trim());
    Ok(())
}

// ---------- notation ----------

fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            '’' => '\'',
            '\u{a0}' | '\u{202f}' => ' ',
            other => other,
        })
        .collect::<String>()
        .replace('œ', "oe")
}

fn matches(text: &str, facts: &Value) -> bool {
    let t = normalize(text);
    facts.as_array().is_some_and(|groups| {
        groups.iter().all(|g| {
            g.as_array().is_some_and(|words| {
                words
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|w| t.contains(w))
            })
        })
    })
}

/// Fiches, durées des appels, jetons (entrée, sortie, réflexion), échecs.
type Source = (Vec<Card>, Vec<f64>, [u64; 3], usize);

struct Card {
    t: f64,
    line: Option<i64>,
    text: String,
}

fn run_score(args: ScoreArgs) -> Result<()> {
    let expected: Value = serde_json::from_str(&std::fs::read_to_string(&args.expected)?)?;
    let mut ends = BTreeMap::new();
    for row in std::fs::read_to_string(&args.timeline)?.lines().skip(1) {
        let f: Vec<&str> = row.split('\t').collect();
        if let [n, _, _, end] = f[..] {
            ends.insert(n.parse::<usize>()?, end.parse::<f64>()?);
        }
    }
    let elements = expected["elements"].as_array().context("elements")?;
    for path in &args.logs {
        let mut sources: BTreeMap<String, Source> = BTreeMap::new();
        for line in std::fs::read_to_string(path)?.lines() {
            let v: Value = serde_json::from_str(line)?;
            let model = v["model"].as_str().unwrap_or("?").to_owned();
            let entry = sources.entry(model).or_default();
            match v["kind"].as_str() {
                Some("appel") => {
                    let upto = v["upto"].as_u64().unwrap_or(0) as usize;
                    if v["status"] != 200 {
                        entry.3 += 1;
                        continue;
                    }
                    let lat = v["latence"].as_f64().unwrap_or(0.0);
                    entry.1.push(lat);
                    let t = ends.get(&upto).copied().unwrap_or(0.0) + args.stt_delay + lat;
                    for (k, field) in [
                        "promptTokenCount",
                        "candidatesTokenCount",
                        "thoughtsTokenCount",
                    ]
                    .iter()
                    .enumerate()
                    {
                        entry.2[k] += v["usage"][field].as_u64().unwrap_or(0);
                    }
                    if v["fiches"].is_null() {
                        entry.3 += 1;
                    }
                    for c in v["fiches"].as_array().into_iter().flatten() {
                        entry.0.push(Card {
                            t,
                            line: c["replique"].as_i64(),
                            text: format!(
                                "[{}] {}",
                                c["type"].as_str().unwrap_or("?"),
                                c["texte"].as_str().unwrap_or("")
                            ),
                        });
                    }
                }
                Some("tour") => {
                    entry.0.push(Card {
                        t: v["t_debut"].as_f64().unwrap_or(0.0),
                        line: None,
                        text: format!(
                            "{}{}",
                            if v["interrompu"] == true {
                                "(coupé) "
                            } else {
                                ""
                            },
                            v["texte"].as_str().unwrap_or("")
                        ),
                    });
                }
                _ => {}
            }
        }
        for (model, (cards, lats, tokens, failures)) in &sources {
            if cards.is_empty() && lats.is_empty() {
                continue;
            }
            println!("\n=== {} — {model}", path.display());
            let mut used = vec![false; cards.len()];
            let mut hits = 0;
            for el in elements {
                let line = el["ligne"].as_u64().unwrap_or(0) as usize;
                let end = ends.get(&line).copied().unwrap_or(0.0);
                let found = cards
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.t >= end - 0.5 && matches(&c.text, &el["faits"]))
                    .min_by(|a, b| a.1.t.total_cmp(&b.1.t));
                match found {
                    Some((i, c)) => {
                        hits += 1;
                        used[i] = true;
                        println!(
                            "  ✓ {} {:44} +{:4.1} s  {}",
                            el["id"].as_str().unwrap_or(""),
                            el["resume"].as_str().unwrap_or(""),
                            c.t - end,
                            c.text
                        );
                    }
                    None => println!(
                        "  ✗ {} {}",
                        el["id"].as_str().unwrap_or(""),
                        el["resume"].as_str().unwrap_or("")
                    ),
                }
                // Autres fiches sur le même élément : doublons, pas du bruit.
                for (i, c) in cards.iter().enumerate() {
                    if !used[i] && c.t >= end - 0.5 && matches(&c.text, &el["faits"]) {
                        used[i] = true;
                    }
                }
            }
            println!("  touchés : {hits}/{}", elements.len());
            println!("  fiches hors grille (à relire) :");
            for (c, u) in cards.iter().zip(&used) {
                if !u {
                    let at = c.line.map_or(String::new(), |l| format!("réplique {l}, "));
                    println!("    - {at}{:.1} s : {}", c.t, c.text);
                }
            }
            if !lats.is_empty() {
                let mut s = lats.clone();
                s.sort_by(f64::total_cmp);
                println!(
                    "  appels : {} réussis, {failures} échecs ; durée médiane {:.2} s, max {:.2} s ; jetons entrée {} sortie {} réflexion {}",
                    s.len(),
                    s[s.len() / 2],
                    s[s.len() - 1],
                    tokens[0],
                    tokens[1],
                    tokens[2]
                );
            }
        }
    }
    Ok(())
}

// ---------- mode sollicité ----------

const ASK_SYSTEM: &str = "Tu aides « Moi » à répondre tout de suite à son interlocuteur pendant une \
conversation orale en direct. La transcription automatique peut contenir des erreurs de reconnaissance, \
et la dernière réplique peut être incomplète (transcription en cours). Donne directement ce que Moi peut \
dire à voix haute : une ou deux phrases courtes et exactes, en français, sans préambule ni mise en forme. \
Si la dernière réplique contient une erreur factuelle, corrige-la d'abord.";

#[derive(clap::Args)]
struct AskArgs {
    #[arg(long)]
    dialogue: PathBuf,
    /// Rapport de dictée (texte des répliques précédentes).
    #[arg(long)]
    stt: PathBuf,
    /// Journal `transcribe --mode sous-titres --partials` du côté interlocuteur.
    #[arg(long, required_unless_present = "audio")]
    partials: Option<PathBuf>,
    /// Piste 3 : la réplique en cours est envoyée en audio (piste de
    /// l'interlocuteur, 16 kHz) au lieu de son texte provisoire.
    #[arg(long)]
    audio: Option<PathBuf>,
    /// Audio : marge avant le début de la réplique (s).
    #[arg(long, default_value_t = 0.3)]
    audio_lead: f64,
    #[arg(long)]
    timeline: PathBuf,
    #[arg(long)]
    expected: PathBuf,
    /// Répliques après lesquelles Moi demande de l'aide.
    #[arg(long, value_delimiter = ',', default_value = "7,9,11,13,17")]
    points: Vec<usize>,
    /// Instant de l'appui après la fin de la réplique (s).
    #[arg(long, value_delimiter = ',', default_value = "0,0.5")]
    press: Vec<f64>,
    #[arg(long = "model", required = true)]
    models: Vec<String>,
    #[arg(long, default_value_t = 3)]
    repeat: usize,
    /// Réglages : neuve|gardee - complete|flux.
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "neuve-flux,gardee-complete,gardee-flux"
    )]
    configs: Vec<String>,
    /// Attente supplémentaire avant chaque appel (connexion inactive).
    #[arg(long, default_value_t = 0.0)]
    idle: f64,
    #[arg(long, default_value_t = 20)]
    timeout: u64,
    #[arg(long)]
    out: PathBuf,
}

/// Réplique du journal : ses partiels datés, puis son texte définitif.
struct Segment {
    finals_at: f64,
    final_text: String,
    partials: Vec<(f64, usize, String)>,
}

fn segments(path: &Path) -> Result<Vec<Segment>> {
    let mut out: BTreeMap<usize, Segment> = BTreeMap::new();
    for line in std::fs::read_to_string(path)?.lines() {
        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        let Some((t, rest)) = rest.split_once(']') else {
            continue;
        };
        let Ok(t) = t.trim().parse::<f64>() else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some(p) = rest.strip_prefix("partiel #") {
            let (id, p) = p.split_once(' ').context("partiel")?;
            let (count, tail) = p.split_once(" car.) …").context("partiel")?;
            let count: usize = count.trim_start_matches('(').parse()?;
            out.entry(id.parse()?)
                .or_insert(Segment {
                    finals_at: f64::INFINITY,
                    final_text: String::new(),
                    partials: Vec::new(),
                })
                .partials
                .push((t, count, tail.to_owned()));
        } else if let Some(f) = rest.strip_prefix('#') {
            let (id, f) = f.split_once(' ').context("définitif")?;
            let text = f
                .split_once(") ")
                .map_or(f, |(_, x)| x)
                .trim_start_matches("(provisoire) ");
            let seg = out.entry(id.parse()?).or_insert(Segment {
                finals_at: f64::INFINITY,
                final_text: String::new(),
                partials: Vec::new(),
            });
            seg.finals_at = t;
            seg.final_text = text.trim().to_owned();
        }
    }
    Ok(out.into_values().collect())
}

/// Texte de la réplique disponible à l'instant `at` : le définitif s'il est
/// déjà là, sinon le dernier partiel. Les partiels du journal sont tronqués
/// (50 derniers caractères) : le début vient du texte définitif.
/// (texte, nature : « définitif » | « partiel » | « partiel approx. » | « rien »).
fn available(seg: &Segment, at: f64) -> (String, &'static str) {
    if seg.finals_at <= at {
        return (seg.final_text.clone(), "définitif");
    }
    let Some((_, count, tail)) = seg.partials.iter().rfind(|p| p.0 <= at) else {
        return (String::new(), "rien");
    };
    let chars: Vec<char> = seg.final_text.chars().collect();
    let tail_len = tail.chars().count();
    let head_len = count.saturating_sub(tail_len).min(chars.len());
    let head: String = chars[..head_len].iter().collect();
    let expected_tail: String = chars.iter().skip(head_len).take(tail_len).collect();
    let kind = if expected_tail == *tail {
        "partiel"
    } else {
        "partiel approx."
    };
    (format!("{head}{tail}"), kind)
}

fn ask_body(spec: &ModelSpec, prompt: &str, audio: Option<&str>) -> Value {
    let mut generation = json!({"maxOutputTokens": 200});
    if let Some(level) = &spec.level {
        generation["thinkingConfig"] = json!({"thinkingLevel": level});
    }
    json!({
        "systemInstruction": {"parts": [{"text": ASK_SYSTEM}]},
        "contents": [{"role": "user", "parts": match audio {
            Some(data) => json!([{"text": prompt}, {"inlineData": {"mimeType": "audio/wav", "data": data}}]),
            None => json!([{"text": prompt}]),
        }}],
        "generationConfig": generation,
    })
}

/// Extrait [from, to] (s) d'une piste 16 kHz → WAV en base64.
fn wav_base64(samples: &[f32], from: f64, to: f64) -> Result<String> {
    use base64::Engine as _;
    let a = ((from.max(0.0)) * RATE as f64) as usize;
    let b = ((to * RATE as f64) as usize).min(samples.len());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE as u32,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut w = hound::WavWriter::new(&mut cursor, spec)?;
        for &x in &samples[a.min(b)..b] {
            w.write_sample((x.clamp(-1.0, 1.0) * 32767.0) as i16)?;
        }
        w.finalize()?;
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(cursor.into_inner()))
}

struct Timed {
    status: u16,
    first: Option<f64>,
    total: f64,
    text: String,
    usage: Value,
    error: Option<String>,
}

fn part_texts(v: &Value) -> String {
    v.pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p.get("thought") != Some(&json!(true)))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

fn ask_call(agent: &ureq::Agent, key: &str, model: &str, body: &Value, stream: bool) -> Timed {
    ask_call_inner(agent, key, model, body, stream, &mut |_| {})
}

/// `on_first` est appelé dès les premiers mots (secondes depuis l'envoi).
fn ask_call_inner(
    agent: &ureq::Agent,
    key: &str,
    model: &str,
    body: &Value,
    stream: bool,
    on_first: &mut dyn FnMut(f64),
) -> Timed {
    let t = Instant::now();
    let url = if stream {
        format!("{REST}{model}:streamGenerateContent?alt=sse")
    } else {
        format!("{REST}{model}:generateContent")
    };
    let response = match agent
        .post(url)
        .header("x-goog-api-key", key)
        .header("content-type", "application/json")
        .send(body.to_string())
    {
        Ok(r) => r,
        Err(e) => {
            return Timed {
                status: 0,
                first: None,
                total: t.elapsed().as_secs_f64(),
                text: String::new(),
                usage: Value::Null,
                error: Some(redact(&e.to_string(), key)),
            };
        }
    };
    let status = response.status().as_u16();
    let mut text = String::new();
    let mut first = None;
    let mut usage = Value::Null;
    let mut error = None;
    if status != 200 || !stream {
        let raw = response.into_body().read_to_string().unwrap_or_default();
        let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        text = part_texts(&v);
        if !text.is_empty() {
            let f = t.elapsed().as_secs_f64();
            first = Some(f);
            on_first(f);
        }
        usage = v.get("usageMetadata").cloned().unwrap_or(Value::Null);
        error = v
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_owned);
    } else {
        use std::io::BufRead as _;
        let reader = std::io::BufReader::new(response.into_body().into_reader());
        for line in reader.lines() {
            let Ok(line) = line else {
                error = Some("flux interrompu".into());
                break;
            };
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let v: Value = serde_json::from_str(data.trim()).unwrap_or(Value::Null);
            let piece = part_texts(&v);
            if first.is_none() && !piece.trim().is_empty() {
                let f = t.elapsed().as_secs_f64();
                first = Some(f);
                on_first(f);
            }
            text.push_str(&piece);
            if let Some(u) = v.get("usageMetadata") {
                usage = u.clone();
            }
        }
    }
    Timed {
        status,
        first,
        total: t.elapsed().as_secs_f64(),
        text: text.trim().to_owned(),
        usage,
        error,
    }
}

enum Hedge {
    First(usize, f64),
    Done(usize, f64, Timed),
}

/// Demande relancée : si aucun mot n'est arrivé après `after` s (ou si la
/// première échoue avant), une seconde demande identique part sur l'autre
/// connexion ; la première à écrire gagne. Renvoie (résultat, relancée, gagnante).
fn hedged_call(
    agents: [&ureq::Agent; 2],
    key: &str,
    model: &str,
    body: &Value,
    after: f64,
    timeout: Duration,
) -> (Timed, bool, Option<usize>) {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    let start = Instant::now();
    let (tx, rx) = channel::<Hedge>();
    std::thread::scope(|sc| {
        let launch = |i: usize| {
            let tx = tx.clone();
            let agent = agents[i];
            sc.spawn(move || {
                let offset = start.elapsed().as_secs_f64();
                let tx_first = tx.clone();
                let r = ask_call_inner(agent, key, model, body, true, &mut |f| {
                    let _ = tx_first.send(Hedge::First(i, offset + f));
                });
                let _ = tx.send(Hedge::Done(i, offset, r));
            });
        };
        launch(0);
        let mut fired = false;
        let mut winner: Option<(usize, f64)> = None;
        let mut done: [Option<(f64, Timed)>; 2] = [None, None];
        loop {
            let deadline = if !fired && winner.is_none() {
                Duration::from_secs_f64(after)
            } else {
                timeout
            };
            match rx.recv_timeout(deadline.saturating_sub(start.elapsed())) {
                Ok(Hedge::First(i, f)) => {
                    if winner.is_none() {
                        winner = Some((i, f));
                    }
                }
                Ok(Hedge::Done(i, offset, r)) => {
                    let failed = r.status != 200 || r.text.is_empty();
                    done[i] = Some((offset, r));
                    if winner.is_some_and(|(w, _)| w == i) {
                        break;
                    }
                    if failed && !fired {
                        fired = true;
                        launch(1);
                    } else if done.iter().all(Option::is_some)
                        || (failed && winner.is_none() && fired && done[1 - i].is_some())
                    {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) if !fired && winner.is_none() => {
                    fired = true;
                    launch(1);
                }
                Err(_) => break,
            }
        }
        let result = match winner {
            Some((i, f)) => match done[i].take() {
                Some((offset, r)) => Timed {
                    first: Some(f),
                    total: offset + r.total,
                    ..r
                },
                None => Timed {
                    status: 200,
                    first: Some(f),
                    total: start.elapsed().as_secs_f64(),
                    text: String::new(),
                    usage: Value::Null,
                    error: Some("gagnante inachevée".into()),
                },
            },
            None => {
                let errors: Vec<String> = done
                    .iter()
                    .flatten()
                    .filter_map(|(_, r)| r.error.clone())
                    .collect();
                Timed {
                    status: done
                        .iter()
                        .flatten()
                        .map(|(_, r)| r.status)
                        .max()
                        .unwrap_or(0),
                    first: None,
                    total: start.elapsed().as_secs_f64(),
                    text: String::new(),
                    usage: Value::Null,
                    error: Some(if errors.is_empty() {
                        "délai dépassé".into()
                    } else {
                        errors.join(" | ")
                    }),
                }
            }
        };
        (result, fired, winner.map(|(i, _)| i))
    })
}

fn new_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

fn run_ask(args: AskArgs) -> Result<()> {
    let key = key()?;
    let lines = speakers(&args.dialogue)?;
    let texts = stt_report(&args.stt, lines.len())?;
    let segs = match &args.partials {
        Some(p) => segments(p)?,
        None => Vec::new(),
    };
    let track = match &args.audio {
        Some(p) => Some(read_wav(p)?),
        None => None,
    };
    let mut ends = BTreeMap::new();
    let mut starts = BTreeMap::new();
    for row in std::fs::read_to_string(&args.timeline)?.lines().skip(1) {
        let f: Vec<&str> = row.split('\t').collect();
        if let [n, _, start, end] = f[..] {
            ends.insert(n.parse::<usize>()?, end.parse::<f64>()?);
            starts.insert(n.parse::<usize>()?, start.parse::<f64>()?);
        }
    }
    let expected: Value = serde_json::from_str(&std::fs::read_to_string(&args.expected)?)?;
    // Numéro de réplique de l'interlocuteur → indice de segment.
    let autre: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, (w, _))| w == "autre")
        .map(|(i, _)| i + 1)
        .collect();
    let mut jobs = Vec::new();
    for r in 0..args.repeat {
        for (pi, &point) in args.points.iter().enumerate() {
            for &press in &args.press {
                let n = args.configs.len();
                for k in 0..n {
                    jobs.push((r, point, press, args.configs[(k + pi + r) % n].clone()));
                }
            }
        }
    }
    let out = Arc::new(Mutex::new(std::fs::File::create(&args.out)?));
    let timeout = Duration::from_secs(args.timeout);
    let specs: Vec<ModelSpec> = args
        .models
        .iter()
        .map(|s| parse_spec(s))
        .collect::<Result<_>>()?;
    std::thread::scope(|scope| {
        for spec in &specs {
            let (key, lines, texts, segs, ends, autre, jobs, expected, out) = (
                &key,
                &lines,
                &texts,
                &segs,
                &ends,
                &autre,
                &jobs,
                &expected,
                out.clone(),
            );
            let (starts, track, lead) = (&starts, &track, args.audio_lead);
            let idle = args.idle;
            scope.spawn(move || {
                let kept = new_agent(timeout);
                let kept2 = new_agent(timeout);
                let mut last = Instant::now() - Duration::from_secs(60);
                for (r, point, press, config) in jobs {
                    let wait = Duration::from_secs_f64(spec.pause + idle).saturating_sub(last.elapsed());
                    std::thread::sleep(wait);
                    last = Instant::now();
                    let end = ends.get(point).copied().unwrap_or(0.0);
                    let seg = autre.iter().position(|n| n == point).and_then(|i| segs.get(i));
                    let (current, kind, audio) = match track {
                        Some(samples) => {
                            let from = starts.get(point).copied().unwrap_or(0.0) - lead;
                            let data = wav_base64(samples, from, end + press).expect("extrait audio");
                            ("(audio joint)".to_owned(), "audio", Some(data))
                        }
                        None => {
                            let (t, k) = seg.map_or((String::new(), "rien"), |s| available(s, end + press));
                            (t, k, None)
                        }
                    };
                    let mut shown = texts.clone();
                    shown[point - 1] = current.clone();
                    let mut prompt = transcript(lines, &shown, *point, *point);
                    if let Some(cut) = prompt.rfind("\n\nNouvelles répliques") {
                        prompt.truncate(cut);
                    }
                    if audio.is_some() {
                        prompt = prompt.replace(
                            &format!("[{point}] Interlocuteur : (audio joint)"),
                            &format!("[{point}] Interlocuteur : (cette réplique, qui vient de se terminer, est jointe en audio : écoute-la)"),
                        );
                    }
                    prompt.push_str("\n\nMoi demande de l'aide maintenant pour répondre à la dernière réplique.");
                    let fresh;
                    let agent = if config.starts_with("neuve") {
                        fresh = new_agent(timeout);
                        &fresh
                    } else {
                        &kept
                    };
                    let mut hedge_info = (false, None);
                    let res = if let Some(after) = config.strip_prefix("relance") {
                        let after: f64 = after.parse().unwrap_or(1.5);
                        let (r, fired, win) = hedged_call([&kept, &kept2], key, &spec.id, &ask_body(spec, &prompt, audio.as_deref()), after, timeout);
                        hedge_info = (fired, win);
                        r
                    } else if let Some((a, b)) = spec.id.split_once('+') {
                        // Course : la même demande à deux modèles en même temps,
                        // la première réponse non vide gagne.
                        let specs: Vec<ModelSpec> = [a, b].iter().map(|m| parse_spec(m)).collect::<Result<_>>().expect("modèles de la course");
                        let results: Vec<Timed> = std::thread::scope(|sc| {
                            let handles: Vec<_> = specs
                                .iter()
                                .map(|m| {
                                    let body = ask_body(m, &prompt, audio.as_deref());
                                    let agent = &kept;
                                    sc.spawn(move || ask_call(agent, key, &m.id, &body, true))
                                })
                                .collect();
                            handles.into_iter().map(|h| h.join().expect("course")).collect()
                        });
                        let winner = results
                            .iter()
                            .enumerate()
                            .filter(|(_, r)| r.status == 200 && r.first.is_some() && !r.text.is_empty())
                            .min_by(|x, y| x.1.first.unwrap_or(f64::MAX).total_cmp(&y.1.first.unwrap_or(f64::MAX)));
                        match winner {
                            Some((i, r)) => Timed {
                                status: r.status,
                                first: r.first,
                                total: r.total,
                                text: format!("[{}] {}", specs[i].id, r.text),
                                usage: Value::Null,
                                error: None,
                            },
                            None => Timed {
                                status: results.iter().map(|r| r.status).max().unwrap_or(0),
                                first: None,
                                total: results.iter().map(|r| r.total).fold(0.0, f64::max),
                                text: String::new(),
                                usage: Value::Null,
                                error: Some(results.iter().filter_map(|r| r.error.clone()).collect::<Vec<_>>().join(" | ")),
                            },
                        }
                    } else {
                        ask_call(agent, key, &spec.id, &ask_body(spec, &prompt, audio.as_deref()), config.ends_with("flux"))
                    };
                    let element = expected["elements"]
                        .as_array()
                        .and_then(|e| e.iter().find(|e| e["ligne"].as_u64() == Some(*point as u64)));
                    let hit = element.is_some_and(|e| matches(&res.text, &e["faits"]));
                    println!(
                        "{:24} r{r} l{point:2} +{press:.1}s {config:15} {kind:16} HTTP {} premier {:>5} total {:5.2} {}",
                        spec.name,
                        res.status,
                        res.first.map_or("-".into(), |f| format!("{f:.2}")),
                        res.total,
                        if hit { "✓" } else { "✗" }
                    );
                    let rec = json!({"model": spec.name, "repeat": r, "point": point, "press": press,
                        "config": config, "texte_dispo": kind, "derniere": current, "status": res.status,
                        "premier": res.first, "total": res.total, "reponse": res.text, "juste": hit,
                        "usage": res.usage, "erreur": res.error, "relancee": hedge_info.0, "gagnante": hedge_info.1});
                    let mut f = out.lock().expect("verrou");
                    let _ = writeln!(f, "{rec}");
                }
            });
        }
    });
    Ok(())
}

fn main() -> Result<()> {
    voxbridge_gemini::session::install_crypto_provider();
    match Cli::parse().cmd {
        Cmd::Text(a) => run_text(a),
        Cmd::Live(a) => run_live(a),
        Cmd::Score(a) => run_score(a),
        Cmd::Ask(a) => run_ask(a),
    }
}
