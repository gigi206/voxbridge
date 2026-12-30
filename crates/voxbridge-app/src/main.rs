//! voxbridge : traduction vocale temps réel. Sans sous-commande : interface
//! graphique ; sous-commandes : ligne de commande.

mod analyze;
mod appearance;
mod assistant;
mod bubble;
mod clock;
mod dev_shot;
mod dictate;
mod dictation;
mod end;
mod exports;
mod files;
mod flow_text;
mod flows;
mod focus;
mod fonts;
mod gpu;
mod guarded;
mod gui;
mod i18n;
mod icons;
mod incoming;
mod incoming_local;
mod instance;
mod kit;
mod language_names;
mod listen_setup;
mod llama;
mod local_voice;
mod logout;
mod monitor;
mod nvidia;
mod outgoing;
mod overlay;
mod process;
mod reader;
mod recap;
mod record;
mod screen;
mod seance;
mod secrets;
mod services;
mod settings;
mod shared;
mod shortcuts;
mod subtitles;
mod terminal;
mod theme;
mod transcribe;
mod tray;
mod weights_dl;
mod workflow;
mod x11_child;

use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use voxbridge_core::catalog::{self, Activity, EngineId, GeminiFamily, Pick, Slot};
use voxbridge_core::config::{HibikiWeights, Lang, LocalVoice};
use voxbridge_core::usages::engine_name;

use crate::terminal::{say, tell};

/// Attente des modèles locaux à la sortie : chargement ou calcul en cours,
/// plus long lu à froid depuis le disque.
const ONNX_EXIT_WAIT: Duration = Duration::from_secs(20);

/// Avant toute sortie du processus : plus aucun fil dans onnxruntime ni
/// ggml, dont les destructeurs de sortie font planter un chargement en cours
/// (vu avec onnxruntime : SIGSEGV).
pub(crate) fn before_exit() {
    if !voxbridge_sherpa::quiesce(ONNX_EXIT_WAIT) {
        eprintln!("voxbridge : un modèle local tourne encore, sortie quand même");
    }
}

/// Ouvre une adresse ou un fichier dans l'appli du bureau faite pour ; ou
/// pourquoi c'est impossible.
pub(crate) fn open_outside(what: &str) -> Result<(), String> {
    spawn_detached(voxbridge_paths::command("xdg-open").arg(what))
        .map_err(|e| format!("xdg-open{}{e} ({what})", i18n::colon()))
}

/// Lance un programme sans l'attendre ici.
pub(crate) fn spawn_detached(command: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = command.stdin(std::process::Stdio::null()).spawn()?;
    // Attendu à part : sinon il resterait dans la liste des processus.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Version affichée (`--version`, page Réglages) : celle de `Cargo.toml`. Une
/// AppImage construite hors d'un tag y ajoute son commit
/// (`scripts/build_appimage.sh`).
const VERSION: &str = match option_env!("VOXBRIDGE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[derive(Debug, Parser)]
#[command(name = "voxbridge", version = VERSION, about = "Traduction vocale temps réel")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Ouvre l'interface graphique (par défaut).
    Gui,
    /// Liste les micros (sources audio) disponibles.
    Mics,
    /// Télécharge les poids Hibiki (révision épinglée, SHA-256 vérifiés).
    DownloadWeights {
        /// Variante : q8 (≈ 2,3 Go) ou q6k (≈ 1,9 Go, plus légère).
        #[arg(long, value_enum, default_value_t = WeightsArg::Q8)]
        weights: WeightsArg,
    },
    /// Liste les applications qui jouent du son.
    Apps,
    /// Traduit ta voix vers le micro virtuel « Micro traduit ».
    Outgoing(OutgoingArgs),
    /// Traduit le son d'une application dans ton casque.
    Incoming(IncomingArgs),
    /// Lit un texte à voix haute avec la voix de la chaîne de la lecture
    /// (Gemini, service déclaré ou voix locale), ses relais derrière.
    Read(ReadArgs),
    /// Télécharge une voix locale : pocket (227 Mo) ou siwis (70 Mo), SHA-256
    /// vérifiés.
    DownloadVoice {
        #[arg(long, value_enum, default_value_t = LocalVoiceArg::Pocket)]
        voice: LocalVoiceArg,
    },
    /// Liste les modèles Gemini que ta clé peut utiliser, par usage.
    Models,
    /// Essai de la reconnaissance vocale (dictée, sous-titres) sur des WAV.
    Transcribe(transcribe::TranscribeArgs),
    /// Analyse des fichiers audio ou vidéo : sous-titres (.srt) et texte, avec
    /// les interlocuteurs et la traduction au besoin.
    Analyze(analyze::cli::AnalyzeArgs),
    /// Workflows composés par l'utilisateur, depuis le terminal.
    Workflow(workflow::cli::WorkflowArgs),
    /// Sous-titres d'une conversation dans le terminal : l'interlocuteur
    /// (son d'une application) et/ou toi (micro).
    Subtitles(subtitles::cli::SubtitlesArgs),
    /// Assistant en direct dans le terminal, sur les sous-titres : fiches
    /// (mode auto) et réponse à dire sur appui (Entrée), calculée d'avance.
    Assistant(Box<assistant::cli::AssistantArgs>),
    /// Essai de la dictée sans raccourci ni frappe : Entrée pour parler,
    /// Entrée pour finir ; le texte est affiché.
    Dictate(dictate::DictateArgs),
    /// Bulle de dictée (lancée par voxbridge lui-même, ordres sur l'entrée).
    #[command(hide = true)]
    Bubble,
    /// Sous-titres en superposition (lancés par voxbridge lui-même, ordres
    /// sur l'entrée).
    #[command(hide = true)]
    Overlay,
    /// Liste les voix Gemini en français.
    Voices {
        /// Ajoute les voix du français canadien.
        #[arg(long)]
        canada: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum WeightsArg {
    Q8,
    Q6k,
}

impl From<WeightsArg> for HibikiWeights {
    fn from(w: WeightsArg) -> Self {
        match w {
            WeightsArg::Q8 => HibikiWeights::Q8,
            WeightsArg::Q6k => HibikiWeights::Q6k,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum EngineArg {
    Hibiki,
    Gemini,
}

#[derive(Debug, clap::Args)]
struct OutgoingArgs {
    #[arg(long, value_enum)]
    engine: EngineArg,
    /// `node.name` du micro (défaut : source par défaut).
    #[arg(long)]
    mic: Option<String>,
    /// Langue de la traduction.
    #[arg(long, default_value = "en")]
    target: String,
    /// Langue parlée (Hibiki : fr par défaut ; Gemini : détection automatique).
    #[arg(long)]
    source: Option<String>,
    /// Ressemblance de la voix pour Hibiki (1 = sans guidance).
    #[arg(long, default_value_t = 3.0)]
    cfg: f32,
    /// Variante des poids Hibiki.
    #[arg(long, value_enum, default_value_t = WeightsArg::Q8)]
    weights: WeightsArg,
    /// Arrêt automatique après ce nombre de secondes (essais).
    #[arg(long)]
    duration: Option<u64>,
    /// Développement : N démarrages/arrêts dans le même processus (comme la
    /// fenêtre), `--duration` secondes chacun (3 par défaut) ; compte les nœuds
    /// et liens PipeWire après chaque arrêt.
    #[arg(long, hide = true)]
    cycles: Option<u32>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    /// Original baissé pendant que la traduction parle.
    Ducked,
    /// Original laissé tel quel (routage non modifié).
    Unchanged,
    /// Traduction seule.
    Muted,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum IncomingEngineArg {
    /// Gemini, dans le cloud.
    Gemini,
    /// Sur cette machine (écoute `--asr`, Hy-MT3, voix `--tts`), phrase par
    /// phrase.
    Local,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AsrArg {
    Nemotron,
    /// Cohere Nano en direct, réécrit par Cohere à la fin de chaque phrase.
    Cohere,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TtsArg {
    Pocket,
    /// Français seulement.
    Siwis,
}

#[derive(Debug, clap::Args)]
struct IncomingArgs {
    /// `application.name` de l'application (voir `voxbridge apps`).
    #[arg(long)]
    app: String,
    /// Moteur de traduction.
    #[arg(long, value_enum, default_value_t = IncomingEngineArg::Gemini)]
    engine: IncomingEngineArg,
    /// Langue entendue, pour le moteur local (défaut : détection automatique).
    #[arg(long)]
    source: Option<String>,
    /// Voix Pocket du moteur local : nom Kyutai (estelle, juergen, alba…,
    /// 27 ; défaut : celle dont la langue cible est la langue d'origine).
    #[arg(long)]
    voice: Option<String>,
    /// Écoute du moteur local (défaut : nemotron).
    #[arg(long, value_enum)]
    asr: Option<AsrArg>,
    /// Voix du moteur local (défaut : pocket).
    #[arg(long, value_enum)]
    tts: Option<TtsArg>,
    /// Ce que tu entends du son original.
    #[arg(long, value_enum, default_value_t = ModeArg::Ducked)]
    mode: ModeArg,
    /// Niveau de l'original pendant la traduction (mode ducked), de 0 à 1.
    #[arg(long, default_value_t = 0.2)]
    level: f32,
    /// Langue de la traduction.
    #[arg(long, default_value = "fr")]
    target: String,
    /// `node.name` de la sortie (défaut : sortie par défaut).
    #[arg(long)]
    output: Option<String>,
    /// Sous-titres de la traduction à l'écran.
    #[arg(long, value_enum, default_value_t = ScreenArg::Off)]
    screen: ScreenArg,
    /// Arrêt automatique après ce nombre de secondes (essais).
    #[arg(long)]
    duration: Option<u64>,
    /// Développement : voir `outgoing --cycles`.
    #[arg(long, hide = true)]
    cycles: Option<u32>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ScreenArg {
    /// Aucun.
    Off,
    /// La traduction.
    Translation,
    /// Le texte entendu au-dessus de sa traduction.
    WithOriginal,
}

impl From<ScreenArg> for voxbridge_core::config::OnScreen {
    fn from(arg: ScreenArg) -> Self {
        match arg {
            ScreenArg::Off => Self::Off,
            ScreenArg::Translation => Self::Translation,
            ScreenArg::WithOriginal => Self::WithOriginal,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ReaderArg {
    Gemini,
    Local,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LocalVoiceArg {
    Pocket,
    Siwis,
}

impl From<LocalVoiceArg> for LocalVoice {
    fn from(voice: LocalVoiceArg) -> Self {
        match voice {
            LocalVoiceArg::Pocket => LocalVoice::Pocket,
            LocalVoiceArg::Siwis => LocalVoice::Siwis,
        }
    }
}

/// Options de `voxbridge read` : la chaîne de la lecture, retouchée.
#[derive(Debug, clap::Args)]
struct ReadArgs {
    /// Voix en tête : gemini (ses relais derrière) ou local (défaut : celle
    /// de la chaîne de la lecture).
    #[arg(long, value_enum)]
    engine: Option<ReaderArg>,
    /// Voix locale (défaut : celle de la chaîne ; siwis : français
    /// seulement, Pocket lit ailleurs).
    #[arg(long, value_enum)]
    local_voice: Option<LocalVoiceArg>,
    /// Langue du texte (défaut : celle des réglages ; en, fr, de, es, it,
    /// pt, nl).
    #[arg(long)]
    lang: Option<String>,
    /// Voix Pocket (défaut : celle de la chaîne ; estelle, alba…).
    #[arg(long)]
    pocket_voice: Option<String>,
    /// Texte à lire (sinon `--file`).
    #[arg(required_unless_present = "file", conflicts_with = "file")]
    text: Vec<String>,
    /// Fichier texte à lire.
    #[arg(long)]
    file: Option<std::path::PathBuf>,
    /// Voix Gemini (défaut : celle de la chaîne ; voir `voxbridge voices`).
    #[arg(long)]
    voice: Option<String>,
    /// Modèle Gemini TTS en tête (défaut : ceux de la chaîne, le suivant
    /// prenant le relais quand le quota du jour du précédent est épuisé ;
    /// voir `voxbridge models`).
    #[arg(long)]
    model: Option<String>,
    /// `node.name` de la sortie (défaut : celle des réglages, sinon la sortie
    /// par défaut).
    #[arg(long)]
    output: Option<String>,
    /// Développement : taille maximale d'un morceau envoyé à Gemini.
    #[arg(long, hide = true, default_value_t = voxbridge_gemini::tts::MAX_CHUNK_CHARS)]
    chunk_chars: usize,
}

fn main() -> Result<()> {
    // Fournisseur cryptographique de rustls choisi explicitement (ring) : ne
    // dépend pas des fonctionnalités que les dépendances activent.
    voxbridge_gemini::session::install_crypto_provider();
    let cli = Cli::parse();
    // Bulle et superposition : la langue de l'interface qui les lance. La
    // ligne de commande reste en français.
    if let Some(lang) = std::env::var(voxbridge_core::i18n::CHILD_ENV)
        .ok()
        .and_then(|tag| voxbridge_core::i18n::Ui::from_tag(&tag))
    {
        voxbridge_core::i18n::set(lang);
    }
    let result = match cli.cmd {
        None | Some(Cmd::Gui) => gui::run(),
        Some(Cmd::Mics) => outgoing::list_mics(),
        Some(Cmd::DownloadWeights { weights }) => download_weights(weights.into()),
        Some(Cmd::Apps) => incoming::list_apps(),
        Some(Cmd::Outgoing(args)) => outgoing::run(args),
        Some(Cmd::Incoming(args)) => incoming::run(args),
        Some(Cmd::Read(args)) => {
            let text = match &args.file {
                Some(path) => std::fs::read_to_string(path)
                    .with_context(|| format!("lecture de {}", path.display()))?,
                None => args.text.join(" "),
            };
            reader::run_cli(&text, read_settings(&args, &settings::for_command()?)?)
        }
        Some(Cmd::DownloadVoice { voice }) => reader::download_voice_cli(voice.into()),
        Some(Cmd::Models) => list_models(),
        Some(Cmd::Transcribe(args)) => transcribe::run(args),
        Some(Cmd::Analyze(args)) => analyze::cli::run(args),
        Some(Cmd::Workflow(args)) => workflow::cli::run(args),
        Some(Cmd::Subtitles(args)) => subtitles::cli::run(args),
        Some(Cmd::Assistant(args)) => assistant::cli::run(*args),
        Some(Cmd::Dictate(args)) => dictate::run(args),
        Some(Cmd::Bubble) => bubble::run(),
        Some(Cmd::Overlay) => overlay::run(),
        Some(Cmd::Voices { canada }) => {
            let languages: &[&str] = if canada {
                &["fr-FR", "fr-CA"]
            } else {
                &["fr-FR"]
            };
            reader::list_voices_cli(languages)
        }
    };
    before_exit();
    result
}

/// Réglages de `voxbridge read` : la chaîne de la lecture, retouchée par
/// les options.
fn read_settings(args: &ReadArgs, live: &settings::Live) -> Result<reader::ReadSettings> {
    let mut cfg = live.cfg.clone();
    let mut chain = live.chain(Activity::Reading);
    if let Some(lang) = &args.lang {
        cfg.reader.language = Lang::new(lang);
    }
    if args.output.is_some() {
        cfg.reader.output.clone_from(&args.output);
    }
    let picks: Vec<Pick> = chain
        .step(Slot::Voice)
        .map(|s| s.picks().cloned().collect())
        .unwrap_or_default();
    let speech = EngineId::Gemini(GeminiFamily::Speech);
    let gemini = match &args.model {
        Some(model) => Some(Pick::gemini(GeminiFamily::Speech, model)),
        None => picks.iter().find(|p| p.engine == speech).cloned(),
    };
    if args.model.is_some() && matches!(args.engine, Some(ReaderArg::Local)) {
        bail!("--model : modèle de Gemini, pas de --engine local");
    }
    let is_local = |p: &Pick| p.engine.local_voice().is_some();
    let local = args
        .local_voice
        .map(|v| Pick::engine(LocalVoice::from(v).into()))
        .or_else(|| {
            matches!(args.engine, Some(ReaderArg::Local)).then(|| {
                let chosen = picks.iter().find(|p| is_local(p)).cloned();
                chosen.unwrap_or_else(|| Pick::engine(EngineId::Pocket))
            })
        });
    // Une voix en ligne reprise en tête : Gemini demandé, ou celle qui y
    // était quand seule la voix locale change.
    let online = match args.engine {
        Some(ReaderArg::Gemini) => Some(gemini.ok_or_else(|| {
            anyhow::anyhow!("aucun modèle Gemini TTS dans la chaîne de la lecture : --model")
        })?),
        Some(ReaderArg::Local) => None,
        None if args.model.is_some() => gemini,
        None => picks
            .first()
            .filter(|p| !is_local(p) && local.is_some())
            .cloned(),
    };
    // Une voix locale prise passe en tête ; la voix en ligne, prise
    // ensuite, la remet en dernier relais.
    for pick in [local, online].into_iter().flatten() {
        chain = catalog::choose(Activity::Reading, &chain, Slot::Voice, pick).0;
    }
    if let Some(step) = chain.steps.iter_mut().find(|s| s.slot == Slot::Voice) {
        // Une voix d'un moteur qui ne lit pas en premier serait ignorée ; le
        // mettre en tête enverrait le texte en ligne sans que la commande le
        // dise.
        let first = step.picks().next().map(|p| p.engine.clone());
        for (option, voice, engine, hint) in [
            ("--voice", &args.voice, speech, "--engine gemini"),
            (
                "--pocket-voice",
                &args.pocket_voice,
                EngineId::Pocket,
                "--engine local --local-voice pocket",
            ),
        ] {
            let Some(voice) = voice else { continue };
            if first.as_ref() != Some(&engine) {
                let by = first.as_ref().and_then(engine_name).unwrap_or("un service");
                bail!("{option} : la lecture commence par {by} ; ajouter {hint}");
            }
            step.set_voice(&Pick::engine(engine), voice);
        }
    }
    Ok(reader::ReadSettings {
        chunk_chars: args.chunk_chars,
        ..reader::ReadSettings::new(&cfg, &chain)
    })
}

/// Ce que les réglages font des modèles Gemini : « ← dictée », ou « ← dictée
/// (relais) ». Seulement les étapes qui servent : des sous-titres écoutés ici se
/// traduisent ici.
fn gemini_uses(live: &settings::Live) -> Vec<(String, String)> {
    let mut uses = Vec::new();
    for activity in [
        Activity::AppAudio,
        Activity::MyVoice,
        Activity::Conversation,
        Activity::Dictation,
        Activity::Reading,
    ] {
        let chain = live.chain(activity);
        let langs = catalog::langs(&live.cfg, activity);
        let mut steps = catalog::active(activity, &chain, &langs, true);
        if activity == Activity::Conversation {
            steps.extend(catalog::assistant(&chain));
        }
        for step in &steps {
            let usage = match (activity, step.slot) {
                (Activity::AppAudio, _) => "entrant",
                (Activity::MyVoice, _) => "sortant",
                (Activity::Dictation, Slot::Listen) => "dictée",
                (_, Slot::Listen) => "sous-titres",
                (_, Slot::LiveTranslate) => "sous-titres traduits",
                (_, Slot::Correct) => "correction",
                (_, Slot::Voice) => "lecture",
                (_, Slot::Cards) => "assistant",
                (_, Slot::Ask) => "à dire",
                (_, Slot::Recap) => "résumé",
                _ => continue,
            };
            let relays = step.relays().iter().map(|p| (p, " (relais)"));
            for (pick, relay) in std::iter::once((&step.pick, "")).chain(relays) {
                if let (EngineId::Gemini(_), Some(model)) = (&pick.engine, &pick.model) {
                    uses.push((model.clone(), format!("← {usage}{relay}")));
                }
            }
        }
    }
    uses
}

/// Modèles Gemini par famille : ce qui s'en sert ([`gemini_uses`]),
/// « conseillé » (défaut essayé). La liste lue sert aussi de cache à
/// l'interface.
fn list_models() -> Result<()> {
    use voxbridge_gemini::models::{self, Family, ModelCache};

    let key = secrets::require_gemini().map_err(anyhow::Error::msg)?;
    let cache = ModelCache::read(&key).map_err(anyhow::Error::msg)?;
    // Avant l'affichage, que `| head` peut couper. La liste sert quand même.
    if let Err(e) = models::save_cache(&cache) {
        tell!(
            "liste non gardée pour l'interface : {}",
            i18n::io_reason(&e)
        );
    }
    let uses = gemini_uses(&settings::for_command()?);
    for (family, title) in [
        (Family::Translate, "Traduction en direct"),
        (Family::Transcribe, "Transcription en direct"),
        (Family::Speech, "Lecture à voix haute"),
        (Family::Text, "Texte (correction, assistant)"),
    ] {
        say!("{title} :");
        for m in models::of_family(&cache.models, family) {
            let mut marks: Vec<&str> = uses
                .iter()
                .filter(|(model, _)| *model == m.id)
                .map(|(_, mark)| mark.as_str())
                .collect();
            if family.recommended().contains(&m.id.as_str()) {
                marks.push("conseillé");
            }
            say!("  {:<40} {} {}", m.id, m.display_name, marks.join(" · "));
        }
    }
    Ok(())
}

fn download_weights(weights: HibikiWeights) -> Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let (tx, rx) = std::sync::mpsc::channel();
    weights_dl::spawn(
        weights,
        tx,
        Arc::new(AtomicBool::new(false)),
        Arc::new(|| {}),
    );
    let mut last_percent = None;
    for msg in rx {
        match msg {
            weights_dl::DownloadMsg::Progress { file, done, total } => {
                let percent = done * 100 / total.max(1);
                if last_percent != Some(percent / 5) {
                    last_percent = Some(percent / 5);
                    println!("{percent:>3} %  {file}");
                }
            }
            weights_dl::DownloadMsg::Done(result) => {
                return result
                    .map_err(anyhow::Error::msg)
                    .map(|()| println!("poids Hibiki prêts : {}", weights.label()));
            }
        }
    }
    // Son fil s'est arrêté sans rendre de résultat.
    bail!("{}", i18n::stopped_unexpectedly())
}

#[cfg(test)]
mod tests {
    use voxbridge_core::config::{AppConfig, SubtitleEngine};

    use super::*;

    /// La construction de l'AppImage compare cette ligne à la version attendue.
    #[test]
    fn the_command_line_gives_the_version() {
        let shown = Cli::try_parse_from(["voxbridge", "--version"]).unwrap_err();
        assert_eq!(shown.to_string(), format!("voxbridge {VERSION}\n"));
        assert!(VERSION.starts_with(env!("CARGO_PKG_VERSION")), "{VERSION}");
    }

    /// Un modèle Gemini est marqué là où il sert, et là seulement.
    #[test]
    fn gemini_models_are_marked_where_they_serve() {
        let mut cfg = AppConfig::default();
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        cfg.gemini.transcribe_model = "écoute".into();
        cfg.assistant.model = "texte".into();
        cfg.assistant.backup_model = Some("secours".into());
        let uses = |cfg: &AppConfig| {
            let live = settings::Live {
                chains: catalog::Chains::from_config(cfg),
                cfg: cfg.clone(),
            };
            gemini_uses(&live)
        };
        let marked = |cfg: &AppConfig, model: &str| -> Vec<String> {
            let of_model = uses(cfg).into_iter().filter(|(m, _)| m == model);
            of_model.map(|(_, mark)| mark).collect()
        };
        assert!(marked(&cfg, "écoute").contains(&"← sous-titres".to_owned()));
        // « À dire » et le résumé suivent les fiches.
        assert_eq!(
            marked(&cfg, "texte"),
            ["← assistant", "← à dire", "← résumé"]
        );
        assert!(marked(&cfg, "secours").contains(&"← assistant (relais)".to_owned()));
        cfg.assistant.service = Some("s1".into());
        assert!(marked(&cfg, "texte").is_empty());
        // Écoutés ici, les sous-titres sont traduits ici.
        cfg.subtitles.translate = true;
        let translated = |cfg: &AppConfig| {
            let uses = uses(cfg);
            uses.iter()
                .any(|(_, mark)| mark == "← sous-titres traduits")
        };
        assert!(translated(&cfg));
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        assert!(!translated(&cfg));
    }

    /// Une voix donnée à un moteur qui ne lit pas en premier est refusée,
    /// au lieu d'être ignorée.
    #[test]
    fn a_voice_is_only_taken_by_the_engine_that_reads_first() {
        let first = |engine: EngineId| {
            let live = settings::Live::default();
            let chain = live.chain(Activity::Reading);
            let chain =
                catalog::choose(Activity::Reading, &chain, Slot::Voice, Pick::engine(engine)).0;
            let mut live = live;
            *live.chains.get_mut(Activity::Reading) = chain;
            live
        };
        let read = |live: &settings::Live, options: &[&str]| {
            let Some(Cmd::Read(args)) =
                Cli::parse_from([&["voxbridge", "read"], options, &["bonjour"]].concat()).cmd
            else {
                panic!("commande de lecture attendue")
            };
            read_settings(&args, live).map(|_| ())
        };
        let gemini = first(EngineId::Gemini(GeminiFamily::Speech));
        let pocket = first(EngineId::Pocket);
        assert!(read(&gemini, &["--voice", "Kore"]).is_ok());
        assert!(read(&pocket, &["--pocket-voice", "alba"]).is_ok());
        let refused = read(&pocket, &["--voice", "Kore"]).unwrap_err().to_string();
        assert!(refused.contains("--engine gemini"), "{refused}");
        assert!(read(&gemini, &["--pocket-voice", "alba"]).is_err());
        let hint = [
            "--pocket-voice",
            "alba",
            "--engine",
            "local",
            "--local-voice",
            "pocket",
        ];
        assert!(read(&gemini, &hint).is_ok());
        let model = ["--model", "gemini-a", "--engine"];
        assert!(read(&pocket, &[&model[..], &["local"]].concat()).is_err());
        assert!(read(&pocket, &[&model[..], &["gemini"]].concat()).is_ok());
    }

    /// Un moteur de cet ordinateur demandé sans `--engine local` : refusé, au
    /// lieu d'envoyer le son à Gemini.
    #[test]
    fn a_local_engine_is_never_replaced_by_gemini_in_silence() {
        let check = |options: &[&str]| {
            let command = ["voxbridge", "incoming", "--app", "Firefox"];
            let Some(Cmd::Incoming(args)) = Cli::parse_from([&command, options].concat()).cmd
            else {
                panic!("traduction d'une appli attendue")
            };
            incoming::only_local_options(&args).map_err(|e| e.to_string())
        };
        assert_eq!(check(&[]), Ok(()));
        for option in [
            ["--asr", "cohere"],
            ["--tts", "siwis"],
            ["--voice", "alba"],
            ["--source", "en"],
        ] {
            let refused = check(&option).unwrap_err();
            assert!(refused.starts_with(option[0]), "{refused}");
            assert!(refused.contains("--engine local"), "{refused}");
            assert_eq!(
                check(&[&option[..], &["--engine", "local"]].concat()),
                Ok(())
            );
        }
    }
}
