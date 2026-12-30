//! `voxbridge transcribe` : essai des moteurs de reconnaissance sur des
//! fichiers WAV, au rythme réel (comme un micro). Dictée : un fichier = un
//! appui, texte et délai après le relâchement ; un service déclaré reçoit
//! le fichier entier, comme la dictée le lui envoie au relâchement.
//! Sous-titres : fichiers enchaînés (silences entre eux), partiels et finals
//! horodatés.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use voxbridge_core::catalog::{EngineId, Pick};
use voxbridge_core::config::{Lang, LocalAsr, find_service};
use voxbridge_core::stt::{STT_RATE, SttEvent};
use voxbridge_gemini::models::Family;
use voxbridge_gemini::stt::{GeminiStt, Mode, TranscribeConfig};
use voxbridge_sherpa::asr::{self, AsrModel, CohereWorker, Nemotron, NemotronStream, Vad};
use voxbridge_sherpa::stt::{self as local, CohereDictation, LocalSubtitles, SubtitleModels};

use crate::dictation::listeners::{Hosted, Listener};
use crate::listen_setup::{gemini_languages, language};
use crate::terminal::{say, tell};
use crate::{secrets, settings};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EngineArg {
    Gemini,
    Nemotron,
    /// En sous-titres : Cohere Nano en direct, Cohere pour le texte définitif.
    Cohere,
    /// Modèle d'écoute d'un service déclaré (`--service`, `--model`) ;
    /// dictée seulement.
    Service,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ModeArg {
    /// Un fichier = un appui de dictée.
    Dictee,
    /// Fichiers enchaînés, comme le son d'une vidéo.
    SousTitres,
}

#[derive(Debug, clap::Args)]
pub struct TranscribeArgs {
    #[arg(long, value_enum)]
    engine: EngineArg,
    #[arg(long, value_enum, default_value_t = ModeArg::Dictee)]
    mode: ModeArg,
    /// Langue parlée (BCP-47), ou « auto » (Gemini, Nemotron).
    #[arg(long, default_value = "fr-FR")]
    lang: String,
    /// Gemini : mode SMART (mise en forme) au lieu de VERBATIM.
    #[arg(long)]
    smart: bool,
    /// Gemini : modèle de transcription (voir `voxbridge models`) ; service :
    /// son modèle d'écoute.
    #[arg(long)]
    model: Option<String>,
    /// Service déclaré (nom ou identifiant) pour `--engine service`.
    #[arg(long)]
    service: Option<String>,
    /// Dossier des modèles locaux (défaut : ~/.cache/voxbridge/models/sherpa).
    #[arg(long)]
    models_dir: Option<PathBuf>,
    /// Sous-titres : silence entre deux fichiers (s).
    #[arg(long, default_value_t = 3.0)]
    gap: f32,
    /// Développement : pause qui coupe un morceau de dictée Cohere (s).
    #[arg(long, hide = true, default_value_t = local::DICTATION_SILENCE)]
    vad_silence: f32,
    /// Développement : durée maximale d'un morceau de dictée Cohere (s).
    #[arg(long, hide = true, default_value_t = local::DICTATION_MAX_SPEECH)]
    vad_max: f32,
    /// Développement : affiche chaque partiel (sous-titres).
    #[arg(long, hide = true)]
    partials: bool,
    /// Résultats : texte par fichier (dictée) ou JSON {fichier: texte}.
    #[arg(long)]
    out: Option<PathBuf>,
    #[arg(required = true)]
    files: Vec<PathBuf>,
}

const CHUNK: usize = STT_RATE as usize / 10;

/// Appelle `each` avec des blocs de 100 ms, au rythme réel.
fn paced(samples: &[f32], mut each: impl FnMut(&[f32])) {
    let t0 = Instant::now();
    for (i, chunk) in samples.chunks(CHUNK).enumerate() {
        let due = t0 + Duration::from_millis(100 * i as u64);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        each(chunk);
    }
}

fn clip_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    stem.strip_suffix("_16k").unwrap_or(&stem).to_owned()
}

/// Code de `--lang` pour un moteur local.
fn local_lang(args: &TranscribeArgs, kind: LocalAsr) -> Result<String> {
    language(kind, &Lang::new(args.lang.clone())).map_err(anyhow::Error::msg)
}

fn model_dir(args: &TranscribeArgs, model: AsrModel) -> Result<PathBuf> {
    let root = match &args.models_dir {
        Some(dir) => dir.clone(),
        None => voxbridge_paths::models_dir("sherpa").context("HOME absent")?,
    };
    let place = model.place_in(&root);
    match place.installed() {
        Some(dir) => Ok(dir),
        None => bail!(
            "{model:?} absent ou incomplet dans {}",
            place.dir().display()
        ),
    }
}

fn gemini(args: &TranscribeArgs, mode: Mode) -> Result<(GeminiStt, mpsc::Receiver<SttEvent>)> {
    let key = secrets::require_gemini().map_err(anyhow::Error::msg)?;
    let config = TranscribeConfig {
        model: args
            .model
            .clone()
            .unwrap_or_else(|| Family::Transcribe.default_model().to_owned()),
        languages: gemini_languages(&Lang::new(args.lang.clone())),
        smart: args.smart,
        vocabulary: Vec::new(),
    };
    let (tx, rx) = mpsc::channel();
    let stt = GeminiStt::spawn(key, config, mode, tx, Arc::new(|| {}))?;
    Ok((stt, rx))
}

/// Le modèle d'écoute du service déclaré, tel que la dictée l'appelle.
fn hosted(args: &TranscribeArgs) -> Result<Hosted> {
    let wanted = args
        .service
        .as_deref()
        .context("--service : nom ou identifiant")?;
    let model = args
        .model
        .clone()
        .context("--model : modèle d'écoute du service")?;
    let services = settings::for_command()?.cfg.services;
    let service = find_service(&services, wanted)
        .with_context(|| format!("service « {wanted} » non déclaré"))?;
    let pick = Pick::new(EngineId::Service(service.id.clone()), Some(model));
    match Listener::of(&pick, &services) {
        Listener::Service(listener) => Ok(Hosted::new(listener)),
        other => bail!("{}", other.name()),
    }
}

fn cohere(args: &TranscribeArgs) -> Result<CohereWorker> {
    let lang = local_lang(args, LocalAsr::Cohere)?;
    model_dir(args, AsrModel::Silero)?;
    let worker = CohereWorker::spawn(
        model_dir(args, AsrModel::Cohere)?.join(asr::COHERE.0),
        asr::cohere_threads(),
    )
    .map_err(anyhow::Error::msg)?;
    // Chargement avant le premier essai, hors des délais mesurés.
    let t = Instant::now();
    worker
        .submit(vec![0.0; STT_RATE as usize], &lang)
        .recv()
        .context("Cohere arrêté")?
        .map_err(anyhow::Error::msg)?;
    eprintln!("Cohere chargé en {:.1} s", t.elapsed().as_secs_f32());
    Ok(worker)
}

/// Fichier du détecteur de parole, cherché à chaque chargement : une mise à
/// jour l'a peut-être changé de dossier.
fn silero(args: &TranscribeArgs) -> Result<PathBuf> {
    Ok(model_dir(args, AsrModel::Silero)?.join(asr::SILERO.0))
}

pub fn run(args: TranscribeArgs) -> Result<()> {
    match args.mode {
        ModeArg::Dictee => dictation(&args),
        ModeArg::SousTitres => subtitles(&args),
    }
}

fn dictation(args: &TranscribeArgs) -> Result<()> {
    let mut report = String::new();
    let mut lags = Vec::new();
    let mut gemini_stt = None;
    let mut nemotron = None;
    let mut cohere_worker = None;
    let mut service = None;
    match args.engine {
        EngineArg::Service => service = Some(hosted(args)?),
        EngineArg::Gemini => gemini_stt = Some(gemini(args, Mode::Dictation)?),
        EngineArg::Nemotron => {
            nemotron = Some(
                Nemotron::load(&model_dir(args, AsrModel::Nemotron)?)
                    .map_err(anyhow::Error::msg)?,
            )
        }
        EngineArg::Cohere => cohere_worker = Some(cohere(args)?),
    }
    for path in &args.files {
        let samples = asr::read_wav_16k(path).map_err(anyhow::Error::msg)?;
        let (text, lag) = match args.engine {
            EngineArg::Gemini => {
                let (stt, rx) = gemini_stt.as_ref().expect("Gemini démarré");
                stt.begin();
                paced(&samples, |chunk| stt.audio(chunk));
                let t = Instant::now();
                stt.end();
                let text = loop {
                    match rx.recv_timeout(Duration::from_secs(20)) {
                        Ok(SttEvent::Final { text, .. }) => break text,
                        Ok(SttEvent::Failed(e)) => break format!("[échec : {e}]"),
                        Ok(SttEvent::Notice(n)) => eprintln!("{n}"),
                        Ok(
                            SttEvent::Partial { .. }
                            | SttEvent::Original { .. }
                            | SttEvent::OriginalPartial { .. },
                        ) => {}
                        Err(_) => break "[aucune réponse en 20 s]".to_owned(),
                    }
                };
                let lag = t.elapsed();
                // Pause entre deux appuis.
                std::thread::sleep(Duration::from_secs(1));
                (text, lag)
            }
            EngineArg::Nemotron => {
                let model = nemotron.as_ref().expect("Nemotron chargé").clone();
                let mut stream = NemotronStream::new(model, &local_lang(args, LocalAsr::Nemotron)?);
                paced(&samples, |chunk| {
                    stream.accept(chunk);
                });
                let t = Instant::now();
                let text = stream.finish();
                (text, t.elapsed())
            }
            EngineArg::Cohere => {
                let worker = cohere_worker.as_ref().expect("Cohere chargé");
                let vad = Vad::load(&silero(args)?, args.vad_silence, args.vad_max)
                    .map_err(anyhow::Error::msg)?;
                let mut dictation =
                    CohereDictation::new(worker.clone(), vad, &local_lang(args, LocalAsr::Cohere)?);
                paced(&samples, |chunk| dictation.push(chunk));
                let t = Instant::now();
                let text = dictation.finish().map_err(anyhow::Error::msg)?;
                (text, t.elapsed())
            }
            // L'énoncé entier part au relâchement : rien à rejouer au rythme
            // réel, le délai est celui de la requête.
            EngineArg::Service => {
                let hosted = service.as_ref().expect("service prêt");
                let t = Instant::now();
                let text = hosted
                    .transcribe(&samples, &Lang::new(args.lang.clone()))
                    .unwrap_or_else(|e| format!("[échec : {e}]"));
                (text, t.elapsed())
            }
        };
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let line = format!(
            "{file} : final {:.2} s après le relâchement ({:.1} s de parole)\n   {text}",
            lag.as_secs_f32(),
            samples.len() as f32 / STT_RATE as f32
        );
        say!("{line}");
        report.push_str(&line);
        report.push('\n');
        lags.push(lag.as_secs_f32());
    }
    lags.sort_by(f32::total_cmp);
    if let (Some(median), Some(max)) = (lags.get(lags.len() / 2), lags.last()) {
        tell!("délai après le relâchement : médiane {median:.2} s, max {max:.2} s");
    }
    if let Some(out) = &args.out {
        std::fs::write(out, report)?;
    }
    Ok(())
}

/// Segment affiché : dernier texte connu.
struct Shown {
    text: String,
    start: Option<f64>,
    end: Option<f64>,
    provisional: bool,
    /// Instant (temps du flux, s) où le texte définitif est arrivé.
    arrived: f64,
}

enum Runner {
    Gemini(GeminiStt, mpsc::Receiver<SttEvent>),
    Local(Box<LocalSubtitles>),
}

fn subtitles(args: &TranscribeArgs) -> Result<()> {
    if !(0.0..=3600.0).contains(&args.gap) {
        bail!("--gap : entre 0 et 3600 s");
    }
    // 0,5 s de silence, puis chaque fichier suivi de `gap` s.
    let mut audio = vec![0.0f32; STT_RATE as usize / 2];
    let mut clips = Vec::new();
    for path in &args.files {
        let samples = asr::read_wav_16k(path).map_err(anyhow::Error::msg)?;
        clips.push((clip_name(path), audio.len() as f64 / f64::from(STT_RATE)));
        audio.extend(samples);
        audio.extend(std::iter::repeat_n(
            0.0,
            (args.gap * STT_RATE as f32) as usize,
        ));
    }
    // Moteur prêt (modèles chargés, connexion lancée) avant l'horloge.
    let mut runner = match args.engine {
        EngineArg::Service => bail!("un service n'écrit que la dictée (--mode dictee)"),
        EngineArg::Gemini => {
            let (stt, rx) = gemini(args, Mode::Subtitles)?;
            Runner::Gemini(stt, rx)
        }
        EngineArg::Nemotron => {
            let nemotron = Nemotron::load(&model_dir(args, AsrModel::Nemotron)?)
                .map_err(anyhow::Error::msg)?;
            let vad = local::subtitle_vad(&silero(args)?).map_err(anyhow::Error::msg)?;
            Runner::Local(Box::new(LocalSubtitles::new(
                SubtitleModels::Nemotron(nemotron),
                vad,
                &local_lang(args, LocalAsr::Nemotron)?,
            )))
        }
        EngineArg::Cohere => {
            let lang = local_lang(args, LocalAsr::Cohere)?;
            let last = cohere(args)?;
            let nano = model_dir(args, AsrModel::CohereNano)?.join(asr::COHERE_NANO.0);
            let nano =
                CohereWorker::spawn(nano, asr::nano_threads()).map_err(anyhow::Error::msg)?;
            // Fichier lu hors des délais mesurés.
            nano.submit(vec![0.0; STT_RATE as usize], &lang)
                .recv()
                .context("Cohere Nano arrêté")?
                .map_err(anyhow::Error::msg)?;
            let vad = local::subtitle_vad(&silero(args)?).map_err(anyhow::Error::msg)?;
            Runner::Local(Box::new(LocalSubtitles::new(
                SubtitleModels::Cohere { nano, last },
                vad,
                &lang,
            )))
        }
    };
    let mut shown: BTreeMap<u64, Shown> = BTreeMap::new();
    let mut partials = 0usize;
    let t0 = Instant::now();
    let mut handle = |event: SttEvent| {
        let now = t0.elapsed().as_secs_f64();
        match event {
            SttEvent::Partial { id, text } => {
                partials += 1;
                if args.partials {
                    let tail: String = text
                        .chars()
                        .rev()
                        .take(50)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    say!(
                        "[{now:6.2}]   partiel #{id} ({} car.) …{tail}",
                        text.chars().count()
                    );
                }
            }
            SttEvent::Final {
                id,
                text,
                start,
                end,
                provisional,
            } => {
                let tag = if provisional { " (provisoire)" } else { "" };
                let span = match (start, end) {
                    (Some(s), Some(e)) => format!("{s:6.2} → {e:6.2}"),
                    _ => "  ?".to_owned(),
                };
                say!("[{now:6.2}] #{id} ({span}){tag} {text}");
                shown.insert(
                    id,
                    Shown {
                        text,
                        start,
                        end,
                        provisional,
                        arrived: now,
                    },
                );
            }
            SttEvent::Original { .. } | SttEvent::OriginalPartial { .. } => {}
            SttEvent::Notice(n) => {
                say!("[{now:6.2}] {n}");
            }
            SttEvent::Failed(e) => {
                say!("[{now:6.2}] ÉCHEC {e}");
            }
        }
    };
    match &mut runner {
        Runner::Gemini(stt, rx) => {
            paced(&audio, |chunk| {
                stt.audio(chunk);
                while let Ok(event) = rx.try_recv() {
                    handle(event);
                }
            });
            // Derniers finals : silence encore envoyé quelques secondes.
            let silence = vec![0.0f32; STT_RATE as usize * 4];
            paced(&silence, |chunk| {
                stt.audio(chunk);
                while let Ok(event) = rx.try_recv() {
                    handle(event);
                }
            });
        }
        Runner::Local(pipeline) => {
            paced(&audio, |chunk| {
                for event in pipeline.push(chunk) {
                    handle(event);
                }
            });
            for event in pipeline.finish(None) {
                handle(event);
            }
        }
    }
    // Délai du texte définitif après la fin de parole.
    let mut lags: Vec<f64> = shown
        .values()
        .filter(|s| !s.provisional)
        .filter_map(|s| s.end.map(|e| s.arrived - e))
        .collect();
    lags.sort_by(f64::total_cmp);
    if let (Some(median), Some(max)) = (lags.get(lags.len() / 2), lags.last()) {
        tell!(
            "{} segments, {partials} partiels ; texte définitif après la fin de parole : \
             médiane {median:.2} s, max {max:.2} s",
            shown.len()
        );
    }
    if let Some(out) = &args.out {
        // Texte par fichier : segment rangé d'après son début.
        let mut per_clip: Vec<String> = vec![String::new(); clips.len()];
        for s in shown.values() {
            let at = s.start.unwrap_or(s.arrived);
            let k = clips
                .iter()
                .rposition(|(_, t)| *t <= at + 0.05)
                .unwrap_or(0);
            if !per_clip[k].is_empty() {
                per_clip[k].push(' ');
            }
            per_clip[k].push_str(&s.text);
        }
        // Ligne par ligne, et non une table : l'ordre des extraits est gardé,
        // deux fichiers de même nom aussi.
        let mut json = String::from("{\n");
        for (i, ((name, _), text)) in clips.iter().zip(&per_clip).enumerate() {
            let (name, text) = (serde_json::to_string(name)?, serde_json::to_string(text)?);
            let comma = if i + 1 < clips.len() { "," } else { "" };
            writeln!(json, " {name}: {text}{comma}")?;
        }
        json.push('}');
        std::fs::write(out, json)?;
    }
    Ok(())
}
